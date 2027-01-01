<?php

namespace App\Services;

use App\Enums\DvrRecordingStatus;
use App\Facades\PlaylistFacade;
use App\Facades\ProxyFacade;
use App\Http\Controllers\MediaServerProxyController;
use App\Jobs\ResolveAioStreamsChannel;
use App\Jobs\ResolveAioStreamsEpisode;
use App\Models\Channel;
use App\Models\CustomPlaylist;
use App\Models\DvrRecording;
use App\Models\DvrSetting;
use App\Models\Episode;
use App\Models\MediaServerIntegration;
use App\Models\MergedPlaylist;
use App\Models\Network;
use App\Models\Playlist;
use App\Models\PlaylistAlias;
use App\Models\PlaylistAuth;
use App\Models\Scopes\ExcludeAioFailoverClonesScope;
use App\Models\StreamProfile;
use App\Settings\GeneralSettings;
use App\Support\PrivateNetworkGuard;
use Exception;
use Illuminate\Http\Client\ConnectionException;
use Illuminate\Http\Request;
use Illuminate\Support\Collection;
use Illuminate\Support\Facades\Artisan;
use Illuminate\Support\Facades\Cache;
use Illuminate\Support\Facades\Http;
use Illuminate\Support\Facades\Log;
use Illuminate\Support\Facades\Redis;
use Illuminate\Support\Facades\URL;
use InvalidArgumentException;
use Throwable;

class M3uProxyService
{
    /**
     * How long (seconds) a player may cache the redirect to a catchup proxy stream. Seeking
     * players (FFmpeg/mpv) then send their Range requests straight to the proxy instead of
     * back through the editor. Kept below m3u-proxy's idle stream cleanup (STREAM_TIMEOUT,
     * 15s by default) so a cached redirect never points at a stream the proxy has removed.
     */
    public const TIMESHIFT_REDIRECT_MAX_AGE = 10;

    /**
     * How long (seconds) a client's catchup session is remembered. Each reuse first checks
     * that the proxy still has the stream, so this only bounds how long the entry is kept.
     */
    private const TIMESHIFT_SESSION_TTL = 6 * 60 * 60;

    protected string $apiBaseUrl;

    protected ?string $apiPublicUrl;

    protected ?string $apiToken;

    protected bool $autoResolve;

    protected bool $usingFailoverResolver;

    protected bool $stopOldestOnLimit;

    protected ?string $failoverResolverUrl;

    public function __construct()
    {
        $this->apiBaseUrl = rtrim(config('proxy.m3u_proxy_host', ''), '/');
        if ($port = config('proxy.m3u_proxy_port')) {
            $this->apiBaseUrl .= ':'.$port;
        }

        $this->apiPublicUrl = config('proxy.m3u_proxy_public_url') ? rtrim(config('proxy.m3u_proxy_public_url'), '/') : null;
        $this->apiToken = config('proxy.m3u_proxy_token');

        // Default to not stopping oldest on limit
        $this->stopOldestOnLimit = false;

        // Configure URL resolver settings
        $this->autoResolve = false;
        $this->usingFailoverResolver = false;
        $this->failoverResolverUrl = null;

        // Get failover resolver URL (`M3U_PROXY_FAILOVER_RESOLVER_URL` env var), if set
        $configFailoverResolver = config('proxy.m3u_resolver_url');

        // Load settings values
        try {
            // Load settings from GeneralSettings
            $settings = app(GeneralSettings::class);
            $this->stopOldestOnLimit = (bool) ($settings->proxy_stop_oldest_on_limit ?? false);
            $this->autoResolve = (bool) ($settings->m3u_proxy_public_url_auto_resolve ?? false);
            $this->usingFailoverResolver = (bool) ($settings->enable_failover_resolver ?? false);
            $this->failoverResolverUrl = rtrim($settings->failover_resolver_url ?? '', '/');
        } catch (Exception $e) {
        }

        // If config value is set, override settings values for failover resolver configuration
        if (! empty($configFailoverResolver)) {
            $this->usingFailoverResolver = true;
            $this->failoverResolverUrl = rtrim($configFailoverResolver, '/');
        }
    }

    /**
     * Get the current proxy mode: 'embedded' or 'external'
     */
    public function mode(): string
    {
        return config('proxy.external_proxy_enabled') ? 'external' : 'embedded';
    }

    /**
     * Check if failover resolver URL should be used
     */
    public function usingResolver(): bool
    {
        return $this->usingFailoverResolver && ! empty($this->failoverResolverUrl);
    }

    /**
     * Test the resolver URL by asking the proxy to verify it can reach the editor.
     * Returns an array with 'success' boolean and 'message' string.
     *
     * @param  string|null  $url  Optional URL to test instead of the configured failover resolver
     */
    public function testResolver($url = null): array
    {
        if (empty($this->apiBaseUrl)) {
            return [
                'success' => false,
                'message' => 'M3U Proxy base URL is not configured',
            ];
        }

        if (! $url && empty($this->failoverResolverUrl)) {
            return [
                'success' => false,
                'message' => 'Failover resolver URL is not configured',
            ];
        }

        try {
            // Call the proxy's test-url endpoint to verify it can reach the editor
            $endpoint = $this->apiBaseUrl.'/test-connection';
            $response = Http::timeout(15)->acceptJson()
                ->withHeaders($this->apiToken ? [
                    'X-API-Token' => $this->apiToken,
                ] : [])
                ->post($endpoint, [
                    'url' => ($url ?? $this->failoverResolverUrl).'/up', // Use the Laravel health check endpoint
                ]);

            if ($response->successful()) {
                $data = $response->json();

                return [
                    'success' => $data['success'] ?? false,
                    'message' => $data['message'] ?? 'Unknown response from proxy',
                    'url_tested' => $data['url_tested'] ?? $this->failoverResolverUrl,
                ];
            }

            return [
                'success' => false,
                'message' => 'Proxy returned status '.$response->status(),
            ];
        } catch (Exception $e) {
            Log::warning('Failed to test resolver URL', [
                'exception_class' => $e::class,
                'exception_code' => $e->getCode(),
            ]);

            return [
                'success' => false,
                'message' => 'Unable to connect to proxy: '.$e->getMessage(),
            ];
        }
    }

    /**
     * Ask the proxy whether a cookies file path exists and is readable on the proxy host.
     *
     * @return array{valid: bool, message: string}
     */
    public function validateCookiesFilePath(string $path): array
    {
        if (empty($this->apiBaseUrl)) {
            return ['valid' => false, 'message' => 'M3U Proxy base URL is not configured.'];
        }

        try {
            $response = Http::timeout(10)->acceptJson()
                ->withHeaders($this->apiToken ? ['X-API-Token' => $this->apiToken] : [])
                ->get($this->apiBaseUrl.'/validate-cookies-file', ['path' => $path]);

            if ($response->successful()) {
                return $response->json();
            }

            return ['valid' => false, 'message' => 'Proxy returned an unexpected response.'];
        } catch (Exception $e) {
            return ['valid' => false, 'message' => 'Unable to reach proxy: '.$e->getMessage()];
        }
    }

    /**
     * Get active streams count for a specific playlist using metadata filtering
     */
    public static function getPlaylistActiveStreamsCount($playlist): int
    {
        $service = new self;

        if (empty($service->apiBaseUrl)) {
            return 0;
        }

        try {
            $endpoint = $service->apiBaseUrl.'/streams/by-metadata';
            $response = Http::timeout(5)->acceptJson()
                ->withHeaders($service->apiToken ? [
                    'X-API-Token' => $service->apiToken,
                ] : [])
                ->get($endpoint, [
                    'field' => 'playlist_uuid',
                    'value' => $playlist->uuid,
                    'active_only' => true,
                ]);

            if ($response->successful()) {
                $data = $response->json();

                // Return the number of active streams (upstream provider connections),
                // NOT total_clients (which counts proxy-level client connections).
                // When multiple clients share a pooled stream, there is only one
                // upstream provider connection regardless of how many clients watch.
                return $data['total_matching'] ?? 0;
            }

            Log::warning('Failed to fetch playlist streams from m3u-proxy: HTTP '.$response->status());

            return 0;
        } catch (Exception $e) {
            Log::warning('Failed to fetch playlist streams from m3u-proxy', [
                'playlist_uuid' => $playlist->uuid,
                'exception_class' => $e::class,
                'exception_code' => $e->getCode(),
            ]);

            return 0;
        }
    }

    /**
     * Get active streams for a specific playlist using metadata filtering
     * Returns null on failure to distinguish from legitimately empty results
     */
    public static function getPlaylistActiveStreams($playlist, int $retries = 2): ?array
    {
        $service = new self;

        if (empty($service->apiBaseUrl)) {
            Log::warning('Cannot fetch playlist streams: m3u-proxy API URL not configured');

            return null;
        }

        $endpoint = $service->apiBaseUrl.'/streams/by-metadata';
        $attempt = 0;

        while ($attempt < $retries) {
            try {
                $response = Http::timeout(5)->acceptJson()
                    ->withHeaders($service->apiToken ? [
                        'X-API-Token' => $service->apiToken,
                    ] : [])
                    ->get($endpoint, [
                        'field' => 'playlist_uuid',
                        'value' => $playlist->uuid,
                        'active_only' => true,
                    ]);

                if ($response->successful()) {
                    $data = $response->json();

                    return $data['matching_streams'] ?? [];
                }

                Log::warning('Failed to fetch playlist streams from m3u-proxy: HTTP '.$response->status(), [
                    'attempt' => $attempt + 1,
                    'max_attempts' => $retries,
                ]);

                $attempt++;
                if ($attempt < $retries) {
                    sleep(1); // Wait 1 second before retry
                }

            } catch (Exception $e) {
                Log::warning('Failed to fetch playlist streams from m3u-proxy', [
                    'playlist_uuid' => $playlist->uuid,
                    'attempt' => $attempt + 1,
                    'max_attempts' => $retries,
                    'exception_class' => $e::class,
                    'exception_code' => $e->getCode(),
                ]);

                $attempt++;
                if ($attempt < $retries) {
                    sleep(1); // Wait 1 second before retry
                }
            }
        }

        // All retries failed
        Log::error('All attempts to fetch playlist streams from m3u-proxy failed', [
            'playlist_uuid' => $playlist->uuid,
            'attempts' => $retries,
        ]);

        return null;
    }

    /**
     * Check if a specific channel is active using metadata filtering
     */
    public static function isChannelActive(Channel $channel): bool
    {
        $service = new self;

        if (empty($service->apiBaseUrl)) {
            return false;
        }

        try {
            $endpoint = $service->apiBaseUrl.'/streams/by-metadata';
            $response = Http::timeout(5)->acceptJson()
                ->withHeaders($service->apiToken ? [
                    'X-API-Token' => $service->apiToken,
                ] : [])
                ->get($endpoint, [
                    'field' => 'type',
                    'value' => 'channel',
                    'active_only' => true,
                ]);

            if ($response->successful()) {
                $data = $response->json();

                // Check if any matching stream has this channel ID
                foreach ($data['matching_streams'] ?? [] as $stream) {
                    if (
                        isset($stream['metadata']['id']) &&
                        $stream['metadata']['id'] == $channel->id &&
                        $stream['client_count'] > 0
                    ) {
                        return true;
                    }
                }
            }

            return false;
        } catch (Exception $e) {
            Log::warning('Failed to check channel active status', [
                'channel_id' => $channel->id,
                'exception_class' => $e::class,
                'exception_code' => $e->getCode(),
            ]);

            return false;
        }
    }

    /**
     * Get active streams count by any metadata field/value combination.
     * Returns the number of distinct upstream connections (streams), not proxy client count.
     */
    public static function getActiveStreamsCountByMetadata(string $field, string $value): int
    {
        $service = new self;

        if (empty($service->apiBaseUrl)) {
            return 0;
        }

        try {
            $endpoint = $service->apiBaseUrl.'/streams/by-metadata';
            $response = Http::timeout(5)->acceptJson()
                ->withHeaders($service->apiToken ? [
                    'X-API-Token' => $service->apiToken,
                ] : [])
                ->get($endpoint, [
                    'field' => $field,
                    'value' => $value,
                    'active_only' => true,
                ]);

            if ($response->successful()) {
                $data = $response->json();

                // Use total_matching (stream count = provider connections), not
                // total_clients (which counts all proxy-level client connections
                // and over-reports when streams are pooled across multiple clients).
                return $data['total_matching'] ?? 0;
            }

            return 0;
        } catch (Exception $e) {
            Log::warning('Failed to get active streams count by metadata', [
                'metadata_field' => $field,
                'exception_class' => $e::class,
                'exception_code' => $e->getCode(),
            ]);

            return 0;
        }
    }

    /**
     * Get the DISTINCT channel ids currently being watched live under the given
     * playlist UUID, whether the stream was opened directly against that playlist
     * (metadata `playlist_uuid`) or through a wrapper (CustomPlaylist/MergedPlaylist)
     * whose channels resolve back to it (metadata `source_playlist_uuid`).
     *
     * Used by DVR capacity accounting so a wrapper's own limit and its source
     * playlist's limit (e.g. a tuner pool) can each be enforced against the
     * streams that actually count toward them.
     *
     * @return array<int, int>
     */
    public static function getActiveLiveChannelIds(string $playlistUuid): array
    {
        $ids = [];

        foreach (['playlist_uuid', 'source_playlist_uuid'] as $field) {
            $service = new self;

            if (empty($service->apiBaseUrl)) {
                return [];
            }

            try {
                $response = Http::timeout(5)->acceptJson()
                    ->withHeaders($service->apiToken ? ['X-API-Token' => $service->apiToken] : [])
                    ->get($service->apiBaseUrl.'/streams/by-metadata', [
                        'field' => $field,
                        'value' => $playlistUuid,
                        'active_only' => true,
                    ]);

                if (! $response->successful()) {
                    continue;
                }

                foreach ($response->json('matching_streams') ?? [] as $stream) {
                    if (($stream['metadata']['type'] ?? null) !== 'channel') {
                        continue;
                    }

                    $channelId = $stream['metadata']['channel_id'] ?? $stream['metadata']['id'] ?? null;
                    if ($channelId !== null) {
                        $ids[(int) $channelId] = true;
                    }
                }
            } catch (Exception $e) {
                Log::warning('Error listing active live channels', [
                    'metadata_field' => $field,
                    'exception' => $e->getMessage(),
                ]);
            }
        }

        return array_keys($ids);
    }

    /**
     * Same as getActiveLiveChannelIds(), but for VOD episode streams (metadata
     * `episode_id`/`id` instead of `channel_id`). Used for wrapper-aware
     * capacity accounting in getEpisodeUrl().
     *
     * @return array<int, int>
     */
    public static function getActiveLiveEpisodeIds(string $playlistUuid): array
    {
        $ids = [];

        foreach (['playlist_uuid', 'source_playlist_uuid'] as $field) {
            $service = new self;

            if (empty($service->apiBaseUrl)) {
                return [];
            }

            try {
                $response = Http::timeout(5)->acceptJson()
                    ->withHeaders($service->apiToken ? ['X-API-Token' => $service->apiToken] : [])
                    ->get($service->apiBaseUrl.'/streams/by-metadata', [
                        'field' => $field,
                        'value' => $playlistUuid,
                        'active_only' => true,
                    ]);

                if (! $response->successful()) {
                    continue;
                }

                foreach ($response->json('matching_streams') ?? [] as $stream) {
                    if (($stream['metadata']['type'] ?? null) !== 'episode') {
                        continue;
                    }

                    $episodeId = $stream['metadata']['episode_id'] ?? $stream['metadata']['id'] ?? null;
                    if ($episodeId !== null) {
                        $ids[(int) $episodeId] = true;
                    }
                }
            } catch (Exception $e) {
                Log::warning('Error listing active live episodes', [
                    'metadata_field' => $field,
                    'exception' => $e->getMessage(),
                ]);
            }
        }

        return array_keys($ids);
    }

    /**
     * List active live streams on the proxy, including their metadata and
     * creation time. Used to pick the oldest LIVE-VIEWER stream to evict when
     * a playlist is at capacity, while excluding DVR-recording-backed channels.
     *
     * @return array<int, array{stream_id: string, created_at: ?string, metadata: array}>
     */
    public function getActiveLiveStreams(): array
    {
        if (empty($this->apiBaseUrl)) {
            return [];
        }

        try {
            $response = Http::timeout(5)->acceptJson()
                ->withHeaders($this->apiToken ? ['X-API-Token' => $this->apiToken] : [])
                ->get($this->apiBaseUrl.'/streams');

            if (! $response->successful()) {
                return [];
            }

            $result = [];
            foreach ($response->json('streams') ?? [] as $stream) {
                if (! ($stream['is_active'] ?? false) || (int) ($stream['client_count'] ?? 0) === 0) {
                    continue;
                }

                $result[] = [
                    'stream_id' => (string) ($stream['stream_id'] ?? ''),
                    'created_at' => $stream['created_at'] ?? null,
                    'metadata' => $stream['metadata'] ?? [],
                ];
            }

            return $result;
        } catch (Exception $e) {
            Log::warning('Failed to list active live streams', [
                'exception' => $e->getMessage(),
            ]);

            return [];
        }
    }

    /**
     * Get active stream counts for multiple metadata values in a single request.
     *
     * Returns a map of value → stream count. Values not found in the proxy
     * are returned with a count of 0. Falls back to all-zeros on failure.
     *
     * @param  string[]  $values
     * @return array<string, int>
     */
    public static function getActiveStreamsCountsBatch(string $field, array $values): array
    {
        if (empty($values)) {
            return [];
        }

        $service = new self;

        if (empty($service->apiBaseUrl)) {
            return array_fill_keys($values, 0);
        }

        try {
            $endpoint = $service->apiBaseUrl.'/streams/counts-by-metadata';
            $response = Http::timeout(5)->acceptJson()
                ->withHeaders($service->apiToken ? [
                    'X-API-Token' => $service->apiToken,
                ] : [])
                ->get($endpoint, [
                    'field' => $field,
                    'values' => implode(',', $values),
                    'active_only' => true,
                ]);

            if ($response->successful()) {
                $counts = $response->json('counts', []);

                // Ensure every requested value has an entry (default 0 for missing)
                foreach ($values as $value) {
                    if (! array_key_exists($value, $counts)) {
                        $counts[$value] = 0;
                    }
                }

                return $counts;
            }

            return array_fill_keys($values, 0);
        } catch (Exception $e) {
            Log::warning('Failed to get batch stream counts', [
                'metadata_field' => $field,
                'value_count' => count($values),
                'exception_class' => $e::class,
                'exception_code' => $e->getCode(),
            ]);

            return array_fill_keys($values, 0);
        }
    }

    /**
     * Get cached active streams count with smart invalidation
     */
    public static function getCachedActiveStreamsCountByMetadata(string $field, string $value, int $cacheTtlSeconds = 2): int
    {
        $cacheKey = "m3u_proxy_active_count:{$field}:{$value}";

        // Try to get from cache first
        $cachedCount = Cache::get($cacheKey);
        if ($cachedCount !== null) {
            return $cachedCount;
        }

        // Fetch fresh count
        $count = self::getActiveStreamsCountByMetadata($field, $value);

        // Cache for specified TTL
        Cache::put($cacheKey, $count, now()->addSeconds($cacheTtlSeconds));

        return $count;
    }

    /**
     * Get cached playlist active streams count
     */
    public static function getCachedPlaylistActiveStreamsCount($playlist, int $cacheTtlSeconds = 2): int
    {
        return self::getCachedActiveStreamsCountByMetadata('playlist_uuid', $playlist->uuid, $cacheTtlSeconds);
    }

    /**
     * Invalidate cache for specific metadata field/value
     */
    public static function invalidateMetadataCache(string $field, string $value): void
    {
        $cacheKey = "m3u_proxy_active_count:{$field}:{$value}";
        Cache::forget($cacheKey);
    }

    /**
     * Invalidate cache when we know a playlist's stream status changed
     */
    public static function invalidatePlaylistCache($playlist): void
    {
        self::invalidateMetadataCache('playlist_uuid', $playlist->uuid);
    }

    /**
     * Stop all streams matching a specific metadata field/value.
     *
     * This is useful for connection limit management - when switching channels
     * on a limited connection playlist, stop the old stream first.
     *
     * @param  string  $field  Metadata field to filter by (e.g., 'playlist_uuid', 'type')
     * @param  string  $value  Value to match
     * @param  int|null  $excludeChannelId  Optional channel ID to exclude (keep this stream)
     * @param  bool  $force  When false, streams with active clients are preserved. Defaults to true (existing behaviour).
     * @param  string|null  $clientId  ID of the disconnecting client. When provided with force=false, the proxy removes this client immediately before evaluating whether other clients remain.
     * @return array Result with deleted_count and success status
     */
    public static function stopStreamsByMetadata(string $field, string $value, ?int $excludeChannelId = null, bool $force = true, ?string $clientId = null): array
    {
        $service = new self;

        if (empty($service->apiBaseUrl)) {
            return [
                'success' => false,
                'message' => 'M3U Proxy base URL is not configured',
                'deleted_count' => 0,
            ];
        }

        try {
            $endpoint = $service->apiBaseUrl.'/streams/by-metadata';
            $params = [
                'field' => $field,
                'value' => $value,
                'force' => $force ? 'true' : 'false',
            ];

            if ($excludeChannelId !== null) {
                $params['exclude_channel_id'] = (string) $excludeChannelId;
            }

            if ($clientId !== null) {
                $params['client_id'] = $clientId;
            }

            $response = Http::timeout(5)->acceptJson()
                ->withHeaders($service->apiToken ? [
                    'X-API-Token' => $service->apiToken,
                ] : [])
                ->withQueryParameters($params)
                ->delete($endpoint);

            if ($response->successful()) {
                $data = $response->json();

                // Invalidate cache since we just stopped streams
                self::invalidateMetadataCache($field, $value);

                Log::debug('Successfully stopped streams by metadata', [
                    'field' => $field,
                    'exclude_channel_id' => $excludeChannelId,
                    'deleted_count' => $data['deleted_count'] ?? 0,
                ]);

                return [
                    'success' => true,
                    'message' => $data['message'] ?? 'Streams stopped successfully',
                    'deleted_count' => $data['deleted_count'] ?? 0,
                    'deleted_streams' => $data['deleted_streams'] ?? [],
                ];
            }

            Log::warning('Failed to stop streams by metadata: HTTP '.$response->status());

            return [
                'success' => false,
                'message' => 'HTTP error: '.$response->status(),
                'deleted_count' => 0,
            ];
        } catch (Exception $e) {
            Log::warning('Failed to stop streams by metadata', [
                'metadata_field' => $field,
                'exclude_channel_id' => $excludeChannelId,
                'exception_class' => $e::class,
                'exception_code' => $e->getCode(),
            ]);

            return [
                'success' => false,
                'message' => $e->getMessage(),
                'deleted_count' => 0,
            ];
        }
    }

    /**
     * Stop streams for a single client's channel/episode, swallowing and logging any
     * failure. Callers are expected to have already verified the caller is allowed to
     * stop this stream (e.g. it belongs to their playlist, or an ownership policy check)
     * before calling this — this only wraps the "stop and don't let a proxy hiccup
     * surface as a 500" behavior shared by every player-facing stop-stream endpoint.
     */
    public static function stopStreamSafely(string $field, string $id, ?string $clientId, string $logMessage = 'Failed to stop player stream'): void
    {
        try {
            self::stopStreamsByMetadata($field, $id, force: false, clientId: $clientId);
        } catch (Exception $e) {
            Log::warning($logMessage, [
                'field' => $field,
                'id' => $id,
                'exception_class' => $e::class,
                'exception_code' => $e->getCode(),
            ]);
        }
    }

    /**
     * Stop all streams for a specific playlist, optionally excluding a channel ID.
     *
     * This is used when switching channels on a connection-limited playlist
     * to free up the connection before starting a new stream.
     *
     * @param  string  $playlistUuid  The playlist UUID
     * @param  int|null  $excludeChannelId  Optional channel ID to exclude (keep this stream)
     * @return array Result with deleted_count and success status
     */
    public static function stopPlaylistStreams(string $playlistUuid, ?int $excludeChannelId = null): array
    {
        return self::stopStreamsByMetadata('playlist_uuid', $playlistUuid, $excludeChannelId);
    }

    /**
     * Stop the OLDEST stream for a specific playlist.
     *
     * This implements a "latest wins" behavior - when a playlist reaches its
     * connection limit, stop the oldest stream to make room for the new one.
     *
     * Only deletes ONE stream (the oldest), unlike stopPlaylistStreams which deletes all.
     *
     * @param  string  $playlistUuid  The playlist UUID
     * @param  int|null  $excludeChannelId  Optional channel ID to exclude (keep this stream)
     * @return array Result with deleted_count and success status
     */
    public static function stopOldestPlaylistStream(string $playlistUuid, ?int $excludeChannelId = null): array
    {
        $service = new self;

        if (empty($service->apiBaseUrl)) {
            return [
                'success' => false,
                'message' => 'M3U Proxy base URL is not configured',
                'deleted_count' => 0,
            ];
        }

        try {
            // Build query parameters for DELETE request
            $params = [
                'field' => 'playlist_uuid',
                'value' => $playlistUuid,
            ];

            if ($excludeChannelId !== null) {
                $params['exclude_channel_id'] = (string) $excludeChannelId;
            }

            // Laravel's Http::delete() doesn't support query params as second argument
            // We need to append them to the URL
            $endpoint = $service->apiBaseUrl.'/streams/oldest-by-metadata?'.http_build_query($params);

            $response = Http::timeout(5)->acceptJson()
                ->withHeaders($service->apiToken ? [
                    'X-API-Token' => $service->apiToken,
                ] : [])
                ->delete($endpoint);

            if ($response->successful()) {
                $data = $response->json();

                // Invalidate cache since we stopped a stream
                if ($data['deleted_count'] > 0) {
                    self::invalidateMetadataCache('playlist_uuid', $playlistUuid);
                }

                Log::debug('Successfully stopped oldest stream for playlist', [
                    'playlist_uuid' => $playlistUuid,
                    'exclude_channel_id' => $excludeChannelId,
                    'stream_age_seconds' => $data['stream_age_seconds'] ?? null,
                    'deleted_count' => $data['deleted_count'] ?? 0,
                ]);

                return [
                    'success' => true,
                    'message' => $data['message'] ?? 'Oldest stream stopped successfully',
                    'deleted_count' => $data['deleted_count'] ?? 0,
                    'deleted_stream' => $data['deleted_stream'] ?? null,
                    'stream_age_seconds' => $data['stream_age_seconds'] ?? null,
                ];
            }

            Log::warning('Failed to stop oldest stream: HTTP '.$response->status());

            return [
                'success' => false,
                'message' => 'HTTP error: '.$response->status(),
                'deleted_count' => 0,
            ];
        } catch (Exception $e) {
            Log::warning('Failed to stop oldest stream for playlist', [
                'playlist_uuid' => $playlistUuid,
                'exclude_channel_id' => $excludeChannelId,
                'exception_class' => $e::class,
                'exception_code' => $e->getCode(),
            ]);

            return [
                'success' => false,
                'message' => $e->getMessage(),
                'deleted_count' => 0,
            ];
        }
    }

    /**
     * Delete the oldest stream matching an arbitrary metadata field/value pair.
     *
     * Generic sibling of stopOldestPlaylistStream() that works with any metadata field.
     */
    public static function stopOldestStreamByMetadata(string $field, string $value, ?int $excludeChannelId = null): array
    {
        $service = new self;

        if (empty($service->apiBaseUrl)) {
            return [
                'success' => false,
                'message' => 'M3U Proxy base URL is not configured',
                'deleted_count' => 0,
            ];
        }

        try {
            $params = ['field' => $field, 'value' => $value];

            if ($excludeChannelId !== null) {
                $params['exclude_channel_id'] = (string) $excludeChannelId;
            }

            $endpoint = $service->apiBaseUrl.'/streams/oldest-by-metadata?'.http_build_query($params);

            $response = Http::timeout(5)->acceptJson()
                ->withHeaders($service->apiToken ? ['X-API-Token' => $service->apiToken] : [])
                ->delete($endpoint);

            if ($response->successful()) {
                $data = $response->json();

                if ($data['deleted_count'] > 0) {
                    self::invalidateMetadataCache($field, $value);
                }

                return [
                    'success' => true,
                    'message' => $data['message'] ?? 'Oldest stream stopped successfully',
                    'deleted_count' => $data['deleted_count'] ?? 0,
                    'deleted_stream' => $data['deleted_stream'] ?? null,
                    'stream_age_seconds' => $data['stream_age_seconds'] ?? null,
                ];
            }

            return [
                'success' => false,
                'message' => 'HTTP error: '.$response->status(),
                'deleted_count' => 0,
            ];
        } catch (Exception $e) {
            Log::warning('Failed to stop oldest stream by metadata', [
                'metadata_field' => $field,
                'exclude_channel_id' => $excludeChannelId,
                'exception_class' => $e::class,
                'exception_code' => $e->getCode(),
            ]);

            return [
                'success' => false,
                'message' => $e->getMessage(),
                'deleted_count' => 0,
            ];
        }
    }

    /**
     * Enforce the per-profile connection limit for resolver backends (Streamlink / yt-dlp).
     *
     * When a stream profile has max_connections set, the total number of active proxy
     * streams using that profile may not exceed the limit. If the limit is already
     * reached, the oldest stream(s) are evicted to make room for the new one.
     *
     * The limit is global across all channels that share this profile — this matches
     * the upstream platform constraint (e.g. a Streamlink account that only allows
     * one concurrent connection, regardless of which channel is being watched).
     */
    private function enforceResolverConnectionLimit(StreamProfile $profile): void
    {
        if (! $profile->isResolver() || $profile->max_connections === null) {
            return;
        }

        $activeCount = self::getActiveStreamsCountByMetadata('profile_id', (string) $profile->id);

        if ($activeCount < $profile->max_connections) {
            return;
        }

        $stopped = 0;

        while ($activeCount >= $profile->max_connections) {
            $result = self::stopOldestStreamByMetadata('profile_id', (string) $profile->id);

            if ($result['deleted_count'] === 0) {
                break;
            }

            $stopped++;
            usleep(100000); // 100ms — allow proxy to clean up before re-counting
            $activeCount = self::getActiveStreamsCountByMetadata('profile_id', (string) $profile->id);
        }

        if ($stopped > 0) {
            Log::debug('Evicted old resolver stream(s) to enforce profile connection limit', [
                'profile_id' => $profile->id,
                'profile_name' => $profile->name,
                'max_connections' => $profile->max_connections,
                'stopped_count' => $stopped,
            ]);
        }
    }

    /**
     * Re-apply a PlaylistAlias's provider URL replacement to a URL picked by a provider profile.
     *
     * When the source playlist has provider profiles, the profile builds the upstream URL
     * instead of the alias, so the alias's own transform never runs. The profile's
     * credentials are kept; only the provider URL is swapped, when the alias entry
     * matching the stream has URL replacement enabled.
     */
    private function applyAliasProviderUrl(string $url, $playlist, Channel|Episode $item): string
    {
        if (! $playlist instanceof PlaylistAlias || $url === '') {
            return $url;
        }

        return $playlist->replaceProviderUrl($url, $item->getEffectivePlaylist()?->xtream_config);
    }

    /**
     * Check whether a PlaylistAuth user is within their per-auth stream limit.
     *
     * When the limit is reached and stop-oldest is enabled (per-auth setting takes
     * precedence over the global setting, with null meaning "use global"), the oldest
     * stream belonging to this auth is evicted to make room for the new one.
     *
     * Returns true if the new stream is allowed, false if it should be blocked.
     */
    private function checkAndEnforceAuthStreamLimit(int $playlistAuthId, ?int $excludeChannelId = null): bool
    {
        $auth = PlaylistAuth::find($playlistAuthId);

        if (! $auth?->max_connections) {
            return true;
        }

        $activeCount = self::getActiveStreamsCountByMetadata('playlist_auth_id', (string) $playlistAuthId);

        if ($activeCount < $auth->max_connections) {
            return true;
        }

        // Per-auth setting takes precedence over global; false falls back to global.
        $stopOldest = $auth->stop_oldest_on_limit
            ? true
            : $this->stopOldestOnLimit;

        if ($stopOldest) {
            $result = self::stopOldestStreamByMetadata('playlist_auth_id', (string) $playlistAuthId, $excludeChannelId);

            if ($result['deleted_count'] > 0) {
                Log::debug('Stopped oldest stream to free per-auth capacity', [
                    'playlist_auth_id' => $playlistAuthId,
                    'max_connections' => $auth->max_connections,
                    'stream_age_seconds' => $result['stream_age_seconds'] ?? null,
                ]);

                usleep(100000); // 100ms — allow proxy to clean up before re-counting
                $activeCount = self::getActiveStreamsCountByMetadata('playlist_auth_id', (string) $playlistAuthId);
            }
        }

        if ($activeCount >= $auth->max_connections) {
            Log::debug('Per-auth stream limit reached, blocking new stream', [
                'playlist_auth_id' => $playlistAuthId,
                'max_connections' => $auth->max_connections,
                'active_count' => $activeCount,
            ]);

            return false;
        }

        return true;
    }

    /**
     * Check if an episode is currently active (being streamed) via m3u-proxy.
     */
    public static function isEpisodeActive(Episode $episode): bool
    {
        $allStreams = (new self)->fetchActiveStreams();
        if (! $allStreams['success']) {
            return false;
        }

        foreach ($allStreams['streams'] as $stream) {
            if (
                isset($stream['metadata']['type'], $stream['metadata']['id']) &&
                $stream['metadata']['type'] === 'episode' &&
                $stream['metadata']['id'] == $episode->id
            ) {
                return $stream['client_count'] > 0;
            }
        }

        return false;
    }

    /**
     * Request or build a channel stream URL from the external m3u-proxy server.
     *
     * @param  Playlist|CustomPlaylist|MergedPlaylist|PlaylistAlias  $playlist
     * @param  Channel  $channel
     * @param  Request|null  $request  Optional request for additional parameters (e.g. timeshift)
     * @param  StreamProfile|null  $profile  Optional stream profile to apply
     * @param  bool  $reuseDvrRecording  Play a DVR recording already in progress for the channel instead of opening a stream
     *
     * @throws Exception when base URL missing or API returns an error
     */
    public function getChannelUrl($playlist, $channel, ?Request $request = null, ?StreamProfile $profile = null, ?string $username = null, ?int $playlistAuthId = null, bool $reuseDvrRecording = true): string
    {
        if (empty($this->apiBaseUrl)) {
            throw new Exception('M3U Proxy base URL is not configured');
        }

        // Get channel ID
        $id = $channel->id;

        // Track the original requested channel and playlist for cross-provider failover pooling
        $originalChannelId = $channel->id;
        $originalPlaylistUuid = $playlist->uuid;

        // The channel the client asked for, which differs from $originalChannelId when the
        // request was swapped to a media-server item or a catchup failover before reaching
        // here. The TV app stops its stream by this id.
        $requestedChannelId = $request?->attributes->get('requested_channel_id') ?? $originalChannelId;

        // The channel's true source Playlist, if it has one - distinct from $playlist,
        // which may be a CustomPlaylist/MergedPlaylist/PlaylistAlias wrapper. Tagged on
        // every stream (regardless of profiles_enabled) so DVR capacity accounting can
        // enforce a source-level limit (e.g. a tuner pool) even when the channel is only
        // ever accessed through an unlimited wrapper.
        $sourcePlaylist = $channel->playlist instanceof Playlist ? $channel->playlist : null;

        // Build client identifier for profile affinity tracking
        $clientIdentifier = ProfileService::buildClientIdentifier($request?->ip(), $username);

        // Determine the source playlist for provider profiles
        // When streaming through a CustomPlaylist, MergedPlaylist, or PlaylistAlias,
        // we need to use the channel's source Playlist for provider profile selection
        // since profiles are defined on the source Playlist, not the custom/merged playlist
        $profileSourcePlaylist = null;
        if ($playlist instanceof Playlist && $playlist->profiles_enabled) {
            // Streaming directly through the Playlist - use it
            $profileSourcePlaylist = $playlist;
        } elseif ($channel->playlist instanceof Playlist && $channel->playlist->profiles_enabled) {
            // Streaming through CustomPlaylist/MergedPlaylist/PlaylistAlias - use channel's source Playlist
            $profileSourcePlaylist = $channel->playlist;
        }

        // When streaming a pooled channel through a MergedPlaylist/CustomPlaylist/PlaylistAlias,
        // $playlist is the wrapper and $originalPlaylistUuid is its UUID. Pool search keys and
        // Redis channel->stream mappings must key on the SOURCE playlist UUID so a stream created
        // via the source playlist is found (and reused) when the same channel is requested through
        // the wrapper. Only applies when a pooled source playlist was resolved above; non-pooled
        // channels keep the wrapper UUID and are unaffected.
        if ($profileSourcePlaylist && $profileSourcePlaylist->uuid !== $originalPlaylistUuid) {
            $originalPlaylistUuid = $profileSourcePlaylist->uuid;
        }

        // IMPORTANT: Check for existing pooled stream BEFORE capacity check AND provider profile selection
        // If a pooled stream exists, we can reuse it without consuming additional capacity
        // We search WITHOUT filtering by provider profile to maximize pooling opportunities:
        //   - The whole point of pooling is to share streams across clients
        //   - It doesn't matter which provider profile account is serving the stream
        //   - This prevents selecting a different profile and failing to detect existing pools
        $existingStreamId = null;
        $selectedProfile = null;
        $reservationId = null;

        // Timeshift/catchup requests require a different upstream URL (/timeshift/ instead of /live/),
        // so they must NEVER reuse an existing pooled live stream. We detect this early and skip
        // all pool reuse paths when timeshift parameters are present on the request.
        $isTimeshiftRequest = PlaylistService::isTimeshiftRequest($request);
        $normalizeLiveOutput = ! $profile && ! $isTimeshiftRequest
            && ($channel->proxy_options['normalize_live_output'] ?? app(GeneralSettings::class)->proxy_normalize_live_output ?? config('proxy.normalize_live_output', false)) === true
            && $this->isNormalizableLiveChannel($channel, PlaylistUrlService::getChannelUrl($channel, $playlist));

        // Catchup players request this URL again for every seek (each Range probe), while the
        // stream from their previous request may still be open. Hand the same client its own
        // running stream back instead of re-running capacity checks (which would count that
        // stream against the client) and provider profile selection on every probe.
        $timeshiftSessionKey = $isTimeshiftRequest
            ? self::timeshiftSessionKey($request, $originalChannelId, $originalPlaylistUuid, $profile, $username)
            : null;
        if ($timeshiftSessionKey !== null) {
            $session = Cache::get($timeshiftSessionKey);

            if ($session && $this->streamExists($session['stream_id'])) {
                Log::debug('Reusing running timeshift stream for the same client and programme window', [
                    'stream_id' => $session['stream_id'],
                    'original_channel_id' => $originalChannelId,
                    'original_playlist_uuid' => $originalPlaylistUuid,
                ]);

                return $session['url'];
            }
        }

        // Before creating a new stream, check if there's an active DVR recording for this channel.
        // If so, route through the editor's DVR HLS proxy so we piggyback off the existing
        // broadcast instead of creating a duplicate upstream connection to the provider.
        if ($reuseDvrRecording && ! $isTimeshiftRequest) {
            $dvrRecording = DvrRecording::where('channel_id', $channel->id)
                ->where('status', DvrRecordingStatus::Recording)
                ->whereNotNull('proxy_network_id')
                ->latest('created_at')
                ->first();

            if ($dvrRecording) {
                Log::debug('DVR recording active for channel — routing through editor HLS proxy', [
                    'channel_id' => $channel->id,
                    'recording_id' => $dvrRecording->id,
                    'proxy_network_id' => $dvrRecording->proxy_network_id,
                ]);

                // Signed for this recording only: the viewer may be a Playlist Auth guest, so
                // the redirect must not carry the owner's credentials.
                return url(URL::signedRoute('dvr.recording.hls.signed', ['uuid' => $dvrRecording->uuid], absolute: false));
            }
        }

        if ($profile) {
            // Search for pooled stream by ORIGINAL channel ID (handles cross-provider failovers).
            // Pass NULL for provider_profile_id to search across ALL profiles.
            // This also acts as proxy verification: if Redis has a key but the proxy has no
            // active stream (e.g. after a proxy restart), the stale key is cleared below.
            $existingStreamId = $this->findExistingPooledStream($originalChannelId, $originalPlaylistUuid, $profile->id, null);

            if ($existingStreamId && ! $isTimeshiftRequest) {
                Log::debug('Reusing existing pooled transcoded stream (bypassing capacity check)', [
                    'stream_id' => $existingStreamId,
                    'original_channel_id' => $originalChannelId,
                    'original_playlist_uuid' => $originalPlaylistUuid,
                    'profile_id' => $profile->id,
                    'note' => 'Pool reuse works across any provider profile',
                ]);

                return $this->buildTranscodeStreamUrl($existingStreamId, $profile->format ?? 'ts', $username);
            } elseif ($existingStreamId && $isTimeshiftRequest) {
                Log::debug('Skipping pool reuse for timeshift request (requires different upstream URL)', [
                    'stream_id' => $existingStreamId,
                    'original_channel_id' => $originalChannelId,
                    'original_playlist_uuid' => $originalPlaylistUuid,
                    'profile_id' => $profile->id,
                ]);
            }

            // If Redis has a channel stream key but the proxy returned no active stream above,
            // the key is stale (proxy was restarted, stream died, webhook missed). Clear it so
            // the profile selection below can proceed without hitting "channel reuse detected".
            if (ProfileService::isChannelStreamActive($originalChannelId, $originalPlaylistUuid)) {
                Log::debug('Clearing stale channel stream key (transcode path, no proxy stream found)', [
                    'original_channel_id' => $originalChannelId,
                    'original_playlist_uuid' => $originalPlaylistUuid,
                    'profile_id' => $profile->id,
                ]);
                ProfileService::clearChannelStreamMapping($originalChannelId, $originalPlaylistUuid);
            }

            // Only select provider profile if we're creating a NEW stream (no pooled stream found)
            // Use profileSourcePlaylist which may be the channel's source playlist when streaming via CustomPlaylist
            // Use selectAndReserveProfile() for atomic select+increment to prevent TOCTOU races
            if ($profileSourcePlaylist) {
                $forceSelect = $profileSourcePlaylist->bypass_provider_limits ?? false;
                [$selectedProfile, $reservationId] = ProfileService::selectAndReserveProfile($profileSourcePlaylist, null, $originalChannelId, $originalPlaylistUuid, $forceSelect, $clientIdentifier);

                if (! $selectedProfile) {
                    // Check if reuse was detected inside the lock (another request is creating this stream).
                    if (ProfileService::isChannelStreamActive($originalChannelId, $originalPlaylistUuid)) {
                        $existingStreamId = $this->findExistingPooledStream($originalChannelId, $originalPlaylistUuid, $profile->id, null);

                        if ($existingStreamId && ! $isTimeshiftRequest) {
                            return $this->buildTranscodeStreamUrl($existingStreamId, $profile->format ?? 'ts', $username);
                        }

                        // Channel stream key exists in Redis but the proxy has no actual stream —
                        // the key is stale. Clear it so the reconciliation + retry below can proceed.
                        Log::debug('Clearing stale channel stream key before reconciliation (transcode path)', [
                            'channel_id' => $originalChannelId,
                            'playlist_uuid' => $originalPlaylistUuid,
                        ]);
                        ProfileService::clearChannelStreamMapping($originalChannelId, $originalPlaylistUuid);
                    }

                    [$selectedProfile, $reservationId] = ProfileService::selectAndReserveProfile($profileSourcePlaylist, null, $originalChannelId, $originalPlaylistUuid, $forceSelect, $clientIdentifier);
                }

                if (! $selectedProfile) {
                    Log::warning('No profiles with capacity available for new stream (after reconciliation)', [
                        'playlist_id' => $profileSourcePlaylist->id,
                        'channel_id' => $id,
                    ]);
                    abort(503, 'All provider profiles have reached their maximum stream limit. Please try again later.');
                }

                Log::debug('Selected provider profile for new stream creation', [
                    'playlist_id' => $profileSourcePlaylist->id,
                    'provider_profile_id' => $selectedProfile?->id,
                    'channel_id' => $id,
                ]);
            }
        }

        // IMPORTANT: Check for existing pooled non-transcoded stream BEFORE capacity check.
        // If a pooled stream exists, we can reuse it without consuming additional capacity.
        // (Same logic as the transcoded pool check above, but for direct streams)
        if (! $profile) {
            $existingStreamId = $this->findExistingPooledStream($originalChannelId, $originalPlaylistUuid, null, null, 'channel', $normalizeLiveOutput);

            if ($existingStreamId && ! $isTimeshiftRequest) {
                Log::debug('Reusing existing pooled direct stream (bypassing capacity check)', [
                    'stream_id' => $existingStreamId,
                    'original_channel_id' => $originalChannelId,
                    'original_playlist_uuid' => $originalPlaylistUuid,
                    'note' => 'Pool reuse works across any provider profile',
                ]);

                $url = PlaylistUrlService::getChannelUrl($channel, $playlist);
                $format = $this->getFormatFromUrl($url);

                // VOD channels: force /stream/ endpoint (see comment in direct stream creation path)
                if (($channel->is_vod ?? false) && ($format === 'hls' || $format === 'm3u8')) {
                    $format = 'raw';
                }

                return $this->buildProxyUrl($existingStreamId, $format, $username);
            } elseif ($existingStreamId && $isTimeshiftRequest) {
                Log::debug('Skipping pool reuse for timeshift request (requires different upstream URL)', [
                    'stream_id' => $existingStreamId,
                    'original_channel_id' => $originalChannelId,
                    'original_playlist_uuid' => $originalPlaylistUuid,
                ]);
            }

            // If Redis has a channel stream key but the proxy returned no active stream above,
            // the key is stale (proxy was restarted, stream died, webhook missed). Clear it so
            // the capacity check and profile selection below can proceed correctly.
            if (ProfileService::isChannelStreamActive($originalChannelId, $originalPlaylistUuid)) {
                Log::debug('Clearing stale channel stream key (direct path, no proxy stream found)', [
                    'original_channel_id' => $originalChannelId,
                    'original_playlist_uuid' => $originalPlaylistUuid,
                ]);
                ProfileService::clearChannelStreamMapping($originalChannelId, $originalPlaylistUuid);
            }
        }

        // Check if the playlist(s) this request counts against have stream limits and are
        // at capacity. Only check capacity if we're about to create a NEW stream (no
        // existing pooled stream found). This check applies regardless of whether provider
        // profiles are enabled - available_streams is the authoritative proxy-level limit.
        //
        // A wrapper playlist (CustomPlaylist/MergedPlaylist/PlaylistAlias) and the channel's
        // true source Playlist can each carry their own independent cap (e.g. a MergedPlaylist
        // limiting guest connections, wrapping an HDHomeRun-style source with a hard tuner
        // limit) - both are enforced.
        $primaryUrl = null;
        $actualChannel = $channel;  // Track the actual channel being used (may differ from original if failover)

        $capacityLimitPlaylists = collect([$sourcePlaylist, $playlist])
            ->filter()
            ->unique('uuid')
            ->filter(fn ($p) => $p->available_streams !== 0)
            ->values();

        if ($capacityLimitPlaylists->isNotEmpty()) {
            // Keep track of original playlist in case we need to check failovers
            $originalUuid = $playlist->uuid;
            $deniedPlaylist = null;

            foreach ($capacityLimitPlaylists as $limitPlaylist) {
                // DVR recordings hold their slot unconditionally (never evicted below), so
                // count them alongside live viewers against this playlist's limit. Direct-URL
                // playlists (e.g. HDHomeRun tuners) never create a proxy stream for a
                // recording, so counting live streams alone would let extra live viewers in
                // while recordings still occupy the underlying tuners.
                $dvrChannelIds = $limitPlaylist->dvrSetting
                    ? $limitPlaylist->dvrSetting->recordings()
                        ->where('status', DvrRecordingStatus::Recording)
                        ->pluck('channel_id')
                        ->map(fn ($c) => (int) $c)
                        ->all()
                    : [];

                $liveIds = array_map('intval', self::getActiveLiveChannelIds($limitPlaylist->uuid));
                $activeStreams = count(array_unique(array_merge($liveIds, $dvrChannelIds)));

                if ($activeStreams >= $limitPlaylist->available_streams) {
                    // Check if "stop oldest on limit" is enabled in settings
                    if ($this->stopOldestOnLimit) {
                        // DVR-wins: recordings keep their slot, so evict the oldest
                        // LIVE-VIEWER stream tied to this playlist (never a recording-backed
                        // one, and never the channel being requested) to make room.
                        $liveCandidates = collect($this->getActiveLiveStreams())
                            ->filter(fn (array $s) => ($s['metadata']['type'] ?? null) === 'channel')
                            ->filter(fn (array $s) => ($s['metadata']['playlist_uuid'] ?? null) === $limitPlaylist->uuid
                                || ($s['metadata']['source_playlist_uuid'] ?? null) === $limitPlaylist->uuid)
                            ->filter(fn (array $s) => (int) ($s['metadata']['channel_id'] ?? $s['metadata']['id'] ?? 0) !== (int) $id)
                            ->filter(fn (array $s) => ! in_array((int) ($s['metadata']['channel_id'] ?? $s['metadata']['id'] ?? 0), $dvrChannelIds, true))
                            ->sortBy(fn (array $s) => (string) ($s['created_at'] ?? ''))
                            ->values();

                        if ($liveCandidates->isNotEmpty()) {
                            $oldest = $liveCandidates->first();
                            $this->stopStream((string) $oldest['stream_id']);

                            Log::debug('Stopped oldest live stream to free capacity for new channel request', [
                                'channel_id' => $id,
                                'limit_playlist_uuid' => $limitPlaylist->uuid,
                                'evicted_stream_id' => $oldest['stream_id'],
                                'evicted_channel_id' => $oldest['metadata']['channel_id'] ?? $oldest['metadata']['id'] ?? null,
                            ]);

                            // Short delay to allow proxy to clean up
                            usleep(100000); // 100ms
                            $liveIds = array_map('intval', self::getActiveLiveChannelIds($limitPlaylist->uuid));
                            $activeStreams = count(array_unique(array_merge($liveIds, $dvrChannelIds)));
                        }
                    }

                    // If still at capacity (either setting disabled, or no evictable
                    // live stream was found), this playlist denies the request.
                    if ($activeStreams >= $limitPlaylist->available_streams) {
                        $deniedPlaylist = $limitPlaylist;
                        break;
                    }
                }
            }

            if ($deniedPlaylist) {
                // Primary/source playlist is at capacity, check failovers
                $failoverChannels = $channel->failoverChannels()
                    ->select([
                        'channels.id',
                        'channels.url',
                        'channels.url_custom',
                        'channels.playlist_id',
                        'channels.custom_playlist_id',
                        'channels.is_vod',
                    ])->get();

                foreach ($failoverChannels as $failoverChannel) {
                    $failoverPlaylist = $failoverChannel->getEffectivePlaylist();

                    // Check if failover playlist has limits and capacity
                    if ($failoverPlaylist->available_streams === 0) {
                        // No limits on this failover playlist, use it
                        $playlist = $failoverPlaylist;
                        $actualChannel = $failoverChannel;  // Track that we're using a failover channel
                        $primaryUrl = PlaylistUrlService::getChannelUrl($failoverChannel, $playlist);
                        break;
                    } else {
                        // Check if failover playlist has capacity
                        $failoverActiveStreams = self::getActiveStreamsCountByMetadata('playlist_uuid', $failoverPlaylist->uuid);

                        if ($failoverActiveStreams < $failoverPlaylist->available_streams) {
                            // Found available failover playlist
                            $playlist = $failoverPlaylist;
                            $actualChannel = $failoverChannel;  // Track that we're using a failover channel
                            $primaryUrl = PlaylistUrlService::getChannelUrl($failoverChannel, $playlist);
                            break;
                        }
                    }
                }

                // If we still have the original playlist, all are at capacity
                if ($playlist->uuid === $originalUuid) {
                    Log::debug('Channel stream request denied - all playlists at capacity', [
                        'channel_id' => $id,
                        'denied_playlist' => $deniedPlaylist->uuid,
                        'denied_limit' => $deniedPlaylist->available_streams,
                    ]);

                    abort(503, 'All playlists have reached their maximum stream limit. Please try again later.');
                }
            }
        }

        // Per-PlaylistAuth stream limit check (only applies when proxy is in use)
        if ($playlistAuthId && ! $this->checkAndEnforceAuthStreamLimit($playlistAuthId, $id)) {
            abort(503, 'You have reached your maximum allowed concurrent streams.');
        }

        // Provider Profile selection for Xtream playlists with profiles enabled
        // Note: If we already selected a profile during pooled stream check, skip this
        // Use profileSourcePlaylist which may be the channel's source playlist when streaming via CustomPlaylist
        // Use selectAndReserveProfile() for atomic select+increment to prevent TOCTOU races
        if (! $selectedProfile && $profileSourcePlaylist) {
            $forceSelect = $profileSourcePlaylist->bypass_provider_limits ?? false;
            [$selectedProfile, $reservationId] = ProfileService::selectAndReserveProfile($profileSourcePlaylist, null, $originalChannelId, $originalPlaylistUuid, $forceSelect, $clientIdentifier);

            if (! $selectedProfile) {
                // Check if reuse was detected inside the lock (another request is creating this stream).
                if (ProfileService::isChannelStreamActive($originalChannelId, $originalPlaylistUuid)) {
                    // Redis mappings do not encode normalization mode. Verify proxy metadata.
                    $existingStreamId = $this->findExistingPooledStream($originalChannelId, $originalPlaylistUuid, null, null, 'channel', $normalizeLiveOutput);

                    if ($existingStreamId && ! $isTimeshiftRequest) {
                        $activeChannelStreams = self::getActiveStreamsCountByMetadata('original_channel_id', (string) $originalChannelId);

                        if ($activeChannelStreams > 0) {
                            $format = $this->getFormatFromUrl($primaryUrl);

                            return $this->buildProxyUrl($existingStreamId, $format, $username);
                        }
                    }

                    // Either no real stream ID in Redis (pending reservation that never completed),
                    // or a real stream ID that no longer exists in the proxy — stale key, clear it.
                    Log::debug('Clearing stale channel stream key before reconciliation', [
                        'channel_id' => $originalChannelId,
                        'playlist_uuid' => $originalPlaylistUuid,
                    ]);
                    ProfileService::clearChannelStreamMapping($originalChannelId, $originalPlaylistUuid);
                }

                // No profiles with capacity - try "stop oldest on limit" before giving up
                if ($this->stopOldestOnLimit) {
                    $stopResult = self::stopOldestPlaylistStream($playlist->uuid, $id);

                    if ($stopResult['deleted_count'] > 0) {
                        Log::debug('Stopped oldest stream to free provider profile capacity', [
                            'channel_id' => $id,
                            'playlist_uuid' => $playlist->uuid,
                            'stream_age_seconds' => $stopResult['stream_age_seconds'] ?? null,
                        ]);

                        // Short delay to allow proxy to clean up and webhook to decrement
                        usleep(200000); // 200ms

                        // Retry profile selection after freeing a slot
                        [$selectedProfile, $reservationId] = ProfileService::selectAndReserveProfile($profileSourcePlaylist, null, $originalChannelId, $originalPlaylistUuid, $forceSelect, $clientIdentifier);
                    }
                }

                if (! $selectedProfile) {
                    Log::warning('No profiles with capacity available (after reconciliation)', [
                        'playlist_id' => $profileSourcePlaylist->id,
                        'channel_id' => $id,
                    ]);
                    abort(503, 'All provider profiles have reached their maximum stream limit. Please try again later.');
                }
            }

            Log::debug('Selected profile for streaming', [
                'profile_id' => $selectedProfile->id,
                'profile_name' => $selectedProfile->name,
                'playlist_id' => $profileSourcePlaylist->id,
                'channel_id' => $id,
            ]);
        }

        // If we didn't already get a primary URL from failover logic, get it now
        if ($primaryUrl === null) {
            // Use the selected profile as context if available
            $urlContext = $selectedProfile ?? $playlist;
            $primaryUrl = PlaylistUrlService::getChannelUrl($channel, $urlContext);

            if ($selectedProfile) {
                $primaryUrl = $this->applyAliasProviderUrl($primaryUrl, $playlist, $channel);
            }
        }
        if (empty($primaryUrl)) {
            throw new Exception('Channel primary URL is empty');
        }

        // Check if timeshift parameters are provided
        if ($isTimeshiftRequest) {
            $primaryUrl = PlaylistService::generateTimeshiftUrl($request, $primaryUrl, $playlist, $channel);
        }

        $userAgent = $playlist->user_agent;

        // Get any custom headers for the current playlist
        $headers = $playlist->custom_headers ?? [];

        // Per-channel #EXTVLCOPT / #KODIPROP overrides captured at import (channels.extvlcopt,
        // channels.kodidrop). Until now these were only ever re-emitted verbatim in our own
        // generated M3U for players like Kodi/VLC to read directly - the proxy itself never saw
        // them. Some CDN edges require the Referer/Cookie/User-Agent the source M3U specified for
        // this specific channel and will reject the proxy's fetch without it, even though the
        // same URL plays fine outside the proxy (in a player that honors these tags itself).
        [$channelUserAgent, $channelHeaders] = $this->resolveChannelHeaderOverrides($channel);
        if ($channelUserAgent) {
            $userAgent = $channelUserAgent;
        }
        $headers = array_merge($headers, $channelHeaders);

        // Media-server-backed channels (Plex/Emby/Jellyfin/WebDAV) store our own API-key-hiding
        // proxy URL (e.g. /media-server/{id}/stream/{item}.{ext}) as their channel URL, since that
        // URL is also handed directly to external clients when the proxy is disabled. When we ARE
        // going through the proxy, resolve it to the real upstream URL here (server-side, never
        // exposed to the client) so the Python proxy fetches Plex/Emby/WebDAV directly instead of
        // looping back through this app's PHP-FPM curl relay for the full duration of playback.
        if ($resolved = $this->resolveMediaServerUpstreamUrl($primaryUrl)) {
            $primaryUrl = $resolved['url'];
            $headers = array_merge($headers, $resolved['headers']);
        }

        // See if channel has any failovers
        // Return bool if using resolver, else array of failover URLs (legacy mode)
        $failovers = $this->usingResolver()
            ? $channel->failoverChannels()->count() > 0
            : $channel->failoverChannels()
                ->select(['channels.id', 'channels.url', 'channels.url_custom', 'channels.playlist_id', 'channels.custom_playlist_id', 'channels.user_id'])->get()
                ->map(function ($ch) use ($playlist, $selectedProfile) {
                    // Use the selected profile as context if available
                    $urlContext = $selectedProfile ?? $playlist;
                    $url = PlaylistUrlService::getChannelUrl($ch, $urlContext);
                    if ($selectedProfile) {
                        $url = $this->applyAliasProviderUrl($url, $playlist, $ch);
                    }

                    return $this->resolveMediaServerUpstreamUrl($url)['url'] ?? $url;
                })
                ->filter()
                ->values()
                ->toArray();

        // Use appropriate endpoint based on whether transcoding profile is provided
        if ($profile) {
            // Note: We already checked for existing pooled stream at the top of this method
            // (before capacity check) to avoid blocking reuse of existing streams.
            // If we reach here, no existing stream was found, so create a new one.

            // Determine if this is a failover stream
            $isFailover = ($actualChannel->id !== $originalChannelId);

            $metadata = [
                'id' => $actualChannel->id,  // Used by proxy exclude_channel_id check
                'channel_id' => (string) $actualChannel->id,  // Searched by stopPlayerStream
                'type' => 'channel',
                'playlist_uuid' => $playlist->uuid,  // Actual playlist being used
                'profile_id' => $profile->id,
                'original_channel_id' => $originalChannelId,  // For cross-provider failover pooling
                'requested_channel_id' => $requestedChannelId,  // Searched by TvApiController::stopPlayerStream
                'original_playlist_uuid' => $originalPlaylistUuid,  // For cross-provider failover pooling
                'is_failover' => $isFailover,
                'strict_live_ts' => $playlist->strict_live_ts ?? false,
                'use_sticky_session' => $playlist->use_sticky_session ?? false,
            ];

            // Tag the true source Playlist for DVR capacity accounting, but only when one
            // exists - the proxy API rejects null metadata values, and a channel with no
            // source Playlist (e.g. created directly under a Custom Playlist) is valid.
            if ($actualChannel->playlist instanceof Playlist) {
                $metadata['source_playlist_uuid'] = $actualChannel->playlist->uuid;
            }

            // Add provider profile ID if using profiles
            if ($selectedProfile) {
                $metadata['provider_profile_id'] = $selectedProfile->id;
            }

            // Track PlaylistAuth ID for per-auth stream limit enforcement
            if ($playlistAuthId) {
                $metadata['playlist_auth_id'] = (string) $playlistAuthId;
            }

            // Catchup streams carry a different upstream URL; tag them so live pool reuse skips them
            if ($isTimeshiftRequest) {
                $metadata['timeshift'] = 'true';
            }

            Log::debug('Creating transcoded stream with provider profile', [
                'channel_id' => $actualChannel->id,
                'original_channel_id' => $originalChannelId,
                'stream_profile_id' => $profile->id,
                'provider_profile_id' => $selectedProfile?->id,
                'is_failover' => $isFailover,
                'failover_count' => is_array($failovers) ? count($failovers) : ($failovers ? 'using_resolver' : 0),
            ]);

            $this->enforceResolverConnectionLimit($profile);

            try {
                $streamId = $this->createTranscodedStream($primaryUrl, $profile, $failovers, $userAgent, $headers, $metadata, $channel->user_id);
            } catch (Exception $e) {
                if ($selectedProfile && $reservationId) {
                    ProfileService::cancelReservation($selectedProfile, $reservationId);
                }
                throw $e;
            }

            Log::debug('Transcoded stream created, finalizing reservation', [
                'stream_id' => $streamId,
                'provider_profile_id' => $selectedProfile?->id,
                'reservation_id' => $reservationId,
            ]);

            // Finalize the reservation with the real stream ID
            if ($selectedProfile && $reservationId) {
                ProfileService::finalizeReservation($selectedProfile, $reservationId, $streamId, $originalChannelId, $originalPlaylistUuid);
            }

            // Return transcoded stream URL
            return $this->rememberTimeshiftSession($timeshiftSessionKey, $streamId, $this->buildTranscodeStreamUrl($streamId, $profile->format ?? 'ts', $username));
        } else {
            // Use direct streaming endpoint
            Log::debug('Creating direct stream', [
                'channel_id' => $id,
                'is_vod' => $actualChannel->is_vod ?? false,
                'provider_profile_id' => $selectedProfile?->id,
                'provider_profile_name' => $selectedProfile?->name,
                'url_transformed' => $selectedProfile !== null,
            ]);

            // Determine if this is a failover stream
            $isFailover = ($actualChannel->id !== $originalChannelId);

            $metadata = [
                'id' => $actualChannel->id,  // Used by proxy exclude_channel_id check
                'channel_id' => (string) $actualChannel->id,  // Searched by stopPlayerStream
                'type' => 'channel',
                'playlist_uuid' => $playlist->uuid,  // Actual playlist being used
                'strict_live_ts' => $playlist->strict_live_ts ?? false,
                'use_sticky_session' => $playlist->use_sticky_session ?? false,
                'original_channel_id' => $originalChannelId,  // For cross-provider failover pooling
                'requested_channel_id' => $requestedChannelId,  // Searched by TvApiController::stopPlayerStream
                'original_playlist_uuid' => $originalPlaylistUuid,  // For cross-provider failover pooling
                'is_failover' => $isFailover,
            ];

            // Tag the true source Playlist for DVR capacity accounting, but only when one
            // exists - the proxy API rejects null metadata values, and a channel with no
            // source Playlist (e.g. created directly under a Custom Playlist) is valid.
            if ($actualChannel->playlist instanceof Playlist) {
                $metadata['source_playlist_uuid'] = $actualChannel->playlist->uuid;
            }

            // Add provider profile ID if using profiles
            if ($selectedProfile) {
                $metadata['provider_profile_id'] = $selectedProfile->id;
            }

            // Track PlaylistAuth ID for per-auth stream limit enforcement
            if ($playlistAuthId) {
                $metadata['playlist_auth_id'] = (string) $playlistAuthId;
            }

            // Catchup streams carry a different upstream URL; tag them so live pool reuse skips them
            if ($isTimeshiftRequest) {
                $metadata['timeshift'] = 'true';
            }

            try {
                $streamId = $this->createStream($primaryUrl, $failovers, $userAgent, $headers, $metadata,
                    $normalizeLiveOutput && $this->isNormalizableLiveChannel($actualChannel, $primaryUrl),
                    $channel->user_id);
            } catch (Exception $e) {
                if ($selectedProfile && $reservationId) {
                    ProfileService::cancelReservation($selectedProfile, $reservationId);
                }
                throw $e;
            }

            Log::debug('Direct stream created, finalizing reservation', [
                'stream_id' => $streamId,
                'provider_profile_id' => $selectedProfile?->id,
                'reservation_id' => $reservationId,
            ]);

            // Finalize the reservation with the real stream ID
            if ($selectedProfile && $reservationId) {
                ProfileService::finalizeReservation($selectedProfile, $reservationId, $streamId, $originalChannelId, $originalPlaylistUuid);
            }

            // Get the format from the URL
            $format = $this->getFormatFromUrl($primaryUrl);

            // For VOD channels, direct (non-transcoded) streams should always use the /stream/
            // endpoint. Xtream VOD source URLs may end in .m3u8 but createStream() proxies raw
            // bytes, not an HLS manifest. Live channels genuinely use HLS so their format is kept.
            if (($actualChannel->is_vod ?? false) && ($format === 'hls' || $format === 'm3u8')) {
                $format = 'raw';
            }

            // Return the direct proxy URL using the stream ID
            return $this->rememberTimeshiftSession($timeshiftSessionKey, $streamId, $this->buildProxyUrl($streamId, $format, $username));
        }
    }

    /**
     * Cache key for one client's catchup session: the same client (client_id when the player
     * sends one, otherwise its user agent) on the same IP and account, watching the same
     * programme window of the same channel with the same transcoding profile.
     */
    private static function timeshiftSessionKey(Request $request, int $originalChannelId, string $originalPlaylistUuid, ?StreamProfile $profile, ?string $username): string
    {
        return 'timeshift_session:'.sha1(implode('|', [
            $request->ip(),
            $request->input('client_id') ?? $request->userAgent(),
            $username,
            $originalPlaylistUuid,
            $originalChannelId,
            $profile?->id,
            $request->input('timeshift_duration'),
            $request->input('timeshift_date'),
            $request->input('utc'),
            $request->input('lutc'),
        ]));
    }

    /**
     * Remember the stream created for a catchup session (see getChannelUrl()) and return its URL.
     */
    private function rememberTimeshiftSession(?string $sessionKey, string $streamId, string $url): string
    {
        if ($sessionKey !== null) {
            Cache::put($sessionKey, ['stream_id' => $streamId, 'url' => $url], self::TIMESHIFT_SESSION_TTL);
        }

        return $url;
    }

    /**
     * Request or build an episode stream URL from the external m3u-proxy server.
     *
     * @param  Playlist|CustomPlaylist|MergedPlaylist|PlaylistAlias  $playlist
     * @param  Episode  $episode
     * @param  StreamProfile|null  $profile  Optional stream profile to apply
     * @param  string|null  $username  Optional Xtream username for client tracking
     *
     * @throws Exception when base URL missing or API returns an error
     */
    public function getEpisodeUrl($playlist, $episode, ?StreamProfile $profile = null, ?string $username = null, ?Request $request = null, ?int $playlistAuthId = null): string
    {
        if (empty($this->apiBaseUrl)) {
            throw new Exception('M3U Proxy base URL is not configured');
        }

        // Link this episode to its series' failover series if a merge hasn't yet (for
        // example an episode added since the last merge). Never blocks playback.
        try {
            app(SeriesFailoverLinker::class)->repairEpisode($episode);
        } catch (Throwable $e) {
            Log::warning('Series failover repair failed', ['episode_id' => $episode->id, 'error' => $e->getMessage()]);
        }

        // Get episode ID
        $id = $episode->id;
        $requestedEpisode = $episode;
        $actualEpisode = $episode;
        $originalEpisodeId = $id;
        $originalPlaylistUuid = $playlist->uuid;

        // The episode the client asked for, which differs from $originalEpisodeId when the
        // request was swapped to a media-server episode before reaching here. The TV app
        // stops its stream by this id.
        $requestedEpisodeId = $request?->attributes->get('requested_episode_id') ?? $originalEpisodeId;

        // The episode's true source Playlist, if it has one - distinct from $playlist,
        // which may be a CustomPlaylist/MergedPlaylist/PlaylistAlias wrapper. See
        // getChannelUrl() for why this is tagged/enforced independently of profiles_enabled.
        $sourcePlaylist = $episode->playlist instanceof Playlist ? $episode->playlist : null;

        // Build client identifier for profile affinity tracking
        $clientIdentifier = ProfileService::buildClientIdentifier($request?->ip(), $username);

        // Determine the source playlist for provider profiles
        // When streaming through a CustomPlaylist, MergedPlaylist, or PlaylistAlias,
        // we need to use the episode's source Playlist for provider profile selection
        $profileSourcePlaylist = null;
        if ($playlist instanceof Playlist && $playlist->profiles_enabled) {
            $profileSourcePlaylist = $playlist;
        } elseif ($episode->playlist instanceof Playlist && $episode->playlist->profiles_enabled) {
            // Streaming through CustomPlaylist/MergedPlaylist/PlaylistAlias - use episode's source Playlist
            $profileSourcePlaylist = $episode->playlist;
        }

        // See getChannelUrl(): key pool search / Redis mappings on the SOURCE playlist UUID
        // when streaming a pooled episode through a wrapper playlist.
        if ($profileSourcePlaylist && $profileSourcePlaylist->uuid !== $originalPlaylistUuid) {
            $originalPlaylistUuid = $profileSourcePlaylist->uuid;
        }

        // Cached failover episodes so the relationship is only queried once per request
        $cachedFailoverEpisodes = null;

        // Check if the playlist(s) this request counts against have stream limits and are
        // at capacity. A wrapper playlist (CustomPlaylist/MergedPlaylist/PlaylistAlias) and
        // the episode's true source Playlist can each carry their own independent cap - see
        // getChannelUrl() for the equivalent live-channel logic this mirrors.
        $capacityLimitPlaylists = collect([$sourcePlaylist, $playlist])
            ->filter()
            ->unique('uuid')
            ->filter(fn ($p) => $p->available_streams !== 0)
            ->values();

        if ($capacityLimitPlaylists->isNotEmpty()) {
            $deniedPlaylist = null;
            $activeStreams = 0;

            foreach ($capacityLimitPlaylists as $limitPlaylist) {
                $activeStreams = count(self::getActiveLiveEpisodeIds($limitPlaylist->uuid));

                if ($activeStreams >= $limitPlaylist->available_streams) {
                    // Check if "stop oldest on limit" is enabled in settings
                    if ($this->stopOldestOnLimit) {
                        // Evict the oldest LIVE episode stream tied to this playlist (never
                        // the episode being requested) to make room for the new one.
                        $liveCandidates = collect($this->getActiveLiveStreams())
                            ->filter(fn (array $s) => ($s['metadata']['type'] ?? null) === 'episode')
                            ->filter(fn (array $s) => ($s['metadata']['playlist_uuid'] ?? null) === $limitPlaylist->uuid
                                || ($s['metadata']['source_playlist_uuid'] ?? null) === $limitPlaylist->uuid)
                            ->filter(fn (array $s) => (int) ($s['metadata']['episode_id'] ?? $s['metadata']['id'] ?? 0) !== (int) $id)
                            ->sortBy(fn (array $s) => (string) ($s['created_at'] ?? ''))
                            ->values();

                        if ($liveCandidates->isNotEmpty()) {
                            $oldest = $liveCandidates->first();
                            $this->stopStream((string) $oldest['stream_id']);

                            Log::debug('Stopped oldest episode stream to free capacity for new episode request', [
                                'episode_id' => $id,
                                'limit_playlist_uuid' => $limitPlaylist->uuid,
                                'evicted_stream_id' => $oldest['stream_id'],
                            ]);

                            // Short delay to allow proxy to clean up
                            usleep(100000); // 100ms
                            $activeStreams = count(self::getActiveLiveEpisodeIds($limitPlaylist->uuid));
                        }
                    }

                    // If still at capacity (either setting disabled, or no evictable
                    // live stream was found), this playlist denies the request.
                    if ($activeStreams >= $limitPlaylist->available_streams) {
                        $deniedPlaylist = $limitPlaylist;
                        break;
                    }
                }
            }

            // If still at capacity, try episode failovers.
            if ($deniedPlaylist) {
                $cachedFailoverEpisodes = $requestedEpisode->failoverEpisodes()->with('playlist')->get();
                foreach ($cachedFailoverEpisodes as $failoverEpisode) {
                    $failoverPlaylist = $failoverEpisode->getEffectivePlaylist();
                    if (! $failoverPlaylist) {
                        continue;
                    }

                    if ($failoverPlaylist->available_streams === 0) {
                        $playlist = $failoverPlaylist;
                        $episode = $failoverEpisode;
                        $actualEpisode = $failoverEpisode;
                        $id = $episode->id;
                        break;
                    }

                    $failoverActiveStreams = self::getActiveStreamsCountByMetadata('playlist_uuid', $failoverPlaylist->uuid);
                    if ($failoverActiveStreams < $failoverPlaylist->available_streams) {
                        $playlist = $failoverPlaylist;
                        $episode = $failoverEpisode;
                        $actualEpisode = $failoverEpisode;
                        $id = $episode->id;
                        break;
                    }
                }

                if ($actualEpisode->id === $originalEpisodeId) {
                    Log::debug('Episode stream request denied - all playlists at capacity', [
                        'episode_id' => $originalEpisodeId,
                        'denied_playlist' => $deniedPlaylist->uuid,
                        'limit' => $deniedPlaylist->available_streams,
                        'active' => $activeStreams,
                    ]);

                    abort(503, 'All playlists have reached their maximum stream limit. Please try again later.');
                }

                $profileSourcePlaylist = null;
                if ($playlist instanceof Playlist && $playlist->profiles_enabled) {
                    $profileSourcePlaylist = $playlist;
                } elseif ($episode->playlist instanceof Playlist && $episode->playlist->profiles_enabled) {
                    $profileSourcePlaylist = $episode->playlist;
                }
            }
        }

        // Per-PlaylistAuth stream limit check (only applies when proxy is in use)
        if ($playlistAuthId && ! $this->checkAndEnforceAuthStreamLimit($playlistAuthId, $id)) {
            abort(503, 'You have reached your maximum allowed concurrent streams.');
        }

        $url = PlaylistUrlService::getEpisodeUrl($episode, $playlist);
        if (empty($url)) {
            throw new Exception('Episode URL is empty');
        }

        $userAgent = $playlist->user_agent;

        // Get any custom headers for the current playlist
        $headers = $playlist->custom_headers ?? [];

        $allFailoverEpisodes = $cachedFailoverEpisodes ?? $requestedEpisode->failoverEpisodes()->with('playlist')->get();
        $remainingFailovers = $allFailoverEpisodes->filter(fn ($fe) => $fe->id !== $actualEpisode->id);

        $failovers = $this->usingResolver()
            ? $remainingFailovers->isNotEmpty()
            : $remainingFailovers->map(function ($failoverEpisode) {
                $failoverPlaylist = $failoverEpisode->getEffectivePlaylist();
                $failoverUrl = $failoverPlaylist ? PlaylistUrlService::getEpisodeUrl($failoverEpisode, $failoverPlaylist) : null;

                return $this->resolveMediaServerUpstreamUrl($failoverUrl)['url'] ?? $failoverUrl;
            })
                ->filter()
                ->values()
                ->toArray();

        // Provider Profile selection for Xtream playlists with profiles enabled
        // Use profileSourcePlaylist which may be the episode's source playlist when streaming via CustomPlaylist
        // Use selectAndReserveProfile() for atomic select+increment to prevent TOCTOU races
        $selectedProfile = null;
        $reservationId = null;
        if ($profileSourcePlaylist) {
            $forceSelect = $profileSourcePlaylist->bypass_provider_limits ?? false;
            [$selectedProfile, $reservationId] = ProfileService::selectAndReserveProfile($profileSourcePlaylist, null, $originalEpisodeId, $originalPlaylistUuid, $forceSelect, $clientIdentifier, 'episode');

            if (! $selectedProfile) {
                // Check if reuse was detected inside the lock (another request is creating this stream).
                if (ProfileService::isChannelStreamActive($originalEpisodeId, $originalPlaylistUuid, 'episode')) {
                    $existingStreamId = $this->findExistingPooledStream($originalEpisodeId, $originalPlaylistUuid, $profile?->id, null, 'episode');

                    if ($existingStreamId) {
                        Log::debug('Reusing existing pooled stream for episode', [
                            'episode_id' => $id,
                            'stream_id' => $existingStreamId,
                        ]);

                        if ($profile) {
                            return $this->buildTranscodeStreamUrl($existingStreamId, $profile->format ?? 'ts', $username);
                        }

                        $format = $this->getFormatFromUrl($url);
                        if ($format === 'hls' || $format === 'm3u8') {
                            $format = 'raw';
                        }

                        return $this->buildProxyUrl($existingStreamId, $format, $username);
                    }

                    // Channel key exists but no proxy stream found — stale key from a failed or
                    // ended stream. Clear it so the retry below can allocate a fresh profile.
                    Log::debug('Clearing stale episode channel stream key before retry', [
                        'episode_id' => $id,
                        'playlist_uuid' => $playlist->uuid,
                    ]);
                    ProfileService::clearChannelStreamMapping($originalEpisodeId, $originalPlaylistUuid, 'episode');
                }

                [$selectedProfile, $reservationId] = ProfileService::selectAndReserveProfile($profileSourcePlaylist, null, $originalEpisodeId, $originalPlaylistUuid, $forceSelect, $clientIdentifier, 'episode');

                // No profiles with capacity - try "stop oldest on limit" before giving up
                if (! $selectedProfile && $this->stopOldestOnLimit) {
                    $stopResult = self::stopOldestPlaylistStream($playlist->uuid, $id);

                    if ($stopResult['deleted_count'] > 0) {
                        Log::debug('Stopped oldest stream to free provider profile capacity for episode', [
                            'episode_id' => $id,
                            'playlist_uuid' => $playlist->uuid,
                        ]);

                        usleep(200000); // 200ms
                        [$selectedProfile, $reservationId] = ProfileService::selectAndReserveProfile($profileSourcePlaylist, null, $originalEpisodeId, $originalPlaylistUuid, $forceSelect, $clientIdentifier, 'episode');
                    }
                }

                if (! $selectedProfile) {
                    Log::warning('No profiles with capacity available for episode (after reconciliation)', [
                        'playlist_id' => $profileSourcePlaylist->id,
                        'episode_id' => $id,
                    ]);
                    abort(503, 'All provider profiles have reached their maximum stream limit. Please try again later.');
                }
            }

            Log::debug('Selected profile for episode streaming', [
                'profile_id' => $selectedProfile->id,
                'profile_name' => $selectedProfile->name,
                'playlist_id' => $profileSourcePlaylist->id,
                'episode_id' => $id,
            ]);

            // Transform URL using selected profile
            $url = $this->applyAliasProviderUrl($selectedProfile->transformEpisodeUrl($episode), $playlist, $episode);
        }

        // Media-server-backed episodes (Plex/Emby/Jellyfin/WebDAV/AIOStreams) store our own
        // API-key-hiding proxy URL as their episode URL, since that URL is also handed directly
        // to external clients when the proxy is disabled. When we ARE going through the proxy,
        // resolve it to the real upstream URL here (server-side, never exposed to the client) so
        // the Python proxy fetches the media server directly instead of looping back through this
        // app's PHP-FPM curl relay for the full duration of playback. Done after the profile
        // transform above, since that can replace $url with a different provider URL.
        if ($resolved = $this->resolveMediaServerUpstreamUrl($url)) {
            $url = $resolved['url'];
            $headers = array_merge($headers, $resolved['headers']);
        }

        // Use appropriate endpoint based on whether transcoding profile is provided
        if ($profile) {
            // First, check if there's already an active pooled transcoded stream for this episode
            // This allows multiple clients to share the same transcoded stream without consuming
            // additional provider connections
            $existingStreamId = $this->findExistingPooledStream($originalEpisodeId, $originalPlaylistUuid, $profile->id, $selectedProfile?->id, 'episode');

            if ($existingStreamId) {
                Log::debug('Reusing existing pooled transcoded stream', [
                    'stream_id' => $existingStreamId,
                    'episode_id' => $id,
                    'playlist_uuid' => $playlist->uuid,
                    'profile_id' => $profile->id,
                    'provider_profile_id' => $selectedProfile?->id,
                ]);

                // Cancel reservation since we're reusing an existing stream
                if ($selectedProfile && $reservationId) {
                    ProfileService::cancelReservation($selectedProfile, $reservationId);
                }

                return $this->buildTranscodeStreamUrl($existingStreamId, $profile->format ?? 'ts', $username);
            }

            // No existing pooled stream found, create a new transcoded stream
            $metadata = [
                'id' => $actualEpisode->id,
                'episode_id' => (string) $actualEpisode->id,  // Searchable by stopPlayerStream
                'type' => 'episode',
                'playlist_uuid' => $playlist->uuid,
                'profile_id' => $profile->id,
                'strict_live_ts' => $playlist->strict_live_ts ?? false,
                'use_sticky_session' => $playlist->use_sticky_session ?? false,
                'original_episode_id' => $originalEpisodeId,           // Enables findExistingPooledStream reuse
                'requested_episode_id' => $requestedEpisodeId,         // Searched by TvApiController::stopPlayerStream
                'original_playlist_uuid' => $originalPlaylistUuid,
                'is_failover' => $actualEpisode->id !== $originalEpisodeId,
            ];

            // Tag the true source Playlist for wrapper-aware capacity accounting, but only
            // when one exists - the proxy API rejects null metadata values, and an episode
            // with no source Playlist (e.g. from a Custom Playlist-only entry) is valid.
            if ($actualEpisode->playlist instanceof Playlist) {
                $metadata['source_playlist_uuid'] = $actualEpisode->playlist->uuid;
            }

            // Add provider profile ID if using profiles
            if ($selectedProfile) {
                $metadata['provider_profile_id'] = $selectedProfile->id;
            }

            // Track PlaylistAuth ID for per-auth stream limit enforcement
            if ($playlistAuthId) {
                $metadata['playlist_auth_id'] = (string) $playlistAuthId;
            }

            try {
                $streamId = $this->createTranscodedStream($url, $profile, $failovers, $userAgent, $headers, $metadata, $episode->user_id);
            } catch (Exception $e) {
                if ($selectedProfile && $reservationId) {
                    ProfileService::cancelReservation($selectedProfile, $reservationId);
                }
                throw $e;
            }

            Log::debug('Created transcoded episode stream with provider profile', [
                'stream_id' => $streamId,
                'episode_id' => $id,
                'stream_profile_id' => $profile->id,
                'provider_profile_id' => $selectedProfile?->id,
            ]);

            // Finalize the reservation with the real stream ID
            if ($selectedProfile && $reservationId) {
                ProfileService::finalizeReservation($selectedProfile, $reservationId, $streamId, $originalEpisodeId, $originalPlaylistUuid, 'episode');
            }

            // Return transcoded stream URL
            return $this->buildTranscodeStreamUrl($streamId, $profile->format ?? 'ts', $username);
        } else {
            // Use direct streaming endpoint
            $metadata = [
                'id' => $actualEpisode->id,
                'episode_id' => (string) $actualEpisode->id,  // Searchable by stopPlayerStream
                'type' => 'episode',
                'playlist_uuid' => $playlist->uuid,
                'strict_live_ts' => $playlist->strict_live_ts ?? false,
                'use_sticky_session' => $playlist->use_sticky_session ?? false,
                'original_episode_id' => $originalEpisodeId,           // Enables findExistingPooledStream reuse
                'requested_episode_id' => $requestedEpisodeId,         // Searched by TvApiController::stopPlayerStream
                'original_playlist_uuid' => $originalPlaylistUuid,
                'is_failover' => $actualEpisode->id !== $originalEpisodeId,
            ];

            // Tag the true source Playlist for wrapper-aware capacity accounting, but only
            // when one exists - the proxy API rejects null metadata values, and an episode
            // with no source Playlist (e.g. from a Custom Playlist-only entry) is valid.
            if ($actualEpisode->playlist instanceof Playlist) {
                $metadata['source_playlist_uuid'] = $actualEpisode->playlist->uuid;
            }

            // Add provider profile ID if using profiles
            if ($selectedProfile) {
                $metadata['provider_profile_id'] = $selectedProfile->id;
            }

            // Track PlaylistAuth ID for per-auth stream limit enforcement
            if ($playlistAuthId) {
                $metadata['playlist_auth_id'] = (string) $playlistAuthId;
            }

            try {
                $streamId = $this->createStream($url, $failovers, $userAgent, $headers, $metadata, ownerId: $episode->user_id);
            } catch (Exception $e) {
                if ($selectedProfile && $reservationId) {
                    ProfileService::cancelReservation($selectedProfile, $reservationId);
                }
                throw $e;
            }

            Log::debug('Created direct episode stream with provider profile', [
                'stream_id' => $streamId,
                'episode_id' => $id,
                'provider_profile_id' => $selectedProfile?->id,
            ]);

            // Finalize the reservation with the real stream ID
            if ($selectedProfile && $reservationId) {
                ProfileService::finalizeReservation($selectedProfile, $reservationId, $streamId, $originalEpisodeId, $originalPlaylistUuid, 'episode');
            }

            // For direct (non-transcoded) streams, always use the /stream/ endpoint.
            // The source URL may have an .m3u8 extension (common for Xtream episode URLs),
            // but createStream() proxies raw bytes — not an HLS manifest — so we must
            // avoid buildProxyUrl routing to the /hls/ endpoint.
            $format = $this->getFormatFromUrl($url);
            if ($format === 'hls' || $format === 'm3u8') {
                $format = 'raw';
            }

            // Return the direct proxy URL using the stream ID
            return $this->buildProxyUrl($streamId, $format, $username);
        }
    }

    /**
     * Trigger a failover for a specific stream on the external proxy.
     * Returns true on success.
     */
    public function triggerFailover(string $streamId): bool
    {
        if (empty($this->apiBaseUrl)) {
            Log::warning('M3U Proxy base URL not configured');

            return false;
        }

        try {
            $endpoint = $this->apiBaseUrl.'/streams/'.$streamId.'/failover';
            $response = Http::timeout(10)->acceptJson()
                ->withHeaders($this->apiToken ? [
                    'X-API-Token' => $this->apiToken,
                ] : [])
                ->post($endpoint);

            if ($response->successful()) {
                Log::debug('Failover triggered successfully', [
                    'stream_id' => $streamId,
                    'status_code' => $response->status(),
                ]);

                return true;
            }

            Log::warning('Failed to trigger failover', [
                'stream_id' => $streamId,
                'status_code' => $response->status(),
            ]);

            return false;
        } catch (Exception $e) {
            Log::error('Error triggering failover', [
                'stream_id' => $streamId,
                'exception_class' => $e::class,
                'exception_code' => $e->getCode(),
            ]);

            return false;
        }
    }

    /**
     * Trigger a failover for all active streams associated with a given channel.
     *
     * Queries the proxy for streams where metadata.id matches the channel ID,
     * then triggers failover for each. Returns a summary of the results.
     *
     * @return array{success: bool, triggered_count: int, stream_ids: list<string>, error?: string}
     */
    public function triggerFailoverForChannel(int $channelId, bool $activeOnly = true): array
    {
        if (empty($this->apiBaseUrl)) {
            return ['success' => false, 'triggered_count' => 0, 'stream_ids' => [], 'error' => 'M3U Proxy base URL not configured'];
        }

        try {
            $endpoint = $this->apiBaseUrl.'/streams/by-metadata';
            $params = ['field' => 'type', 'value' => 'channel'];
            if ($activeOnly) {
                $params['active_only'] = true;
            }

            $response = Http::timeout(5)->acceptJson()
                ->withHeaders($this->apiToken ? [
                    'X-API-Token' => $this->apiToken,
                ] : [])
                ->get($endpoint, $params);

            if (! $response->successful()) {
                return ['success' => false, 'triggered_count' => 0, 'stream_ids' => [], 'error' => 'Failed to fetch streams from proxy'];
            }

            $data = $response->json();
            $streamIds = collect($data['matching_streams'] ?? [])
                ->filter(fn ($stream) => ($stream['metadata']['id'] ?? null) == $channelId)
                ->pluck('stream_id')
                ->values()
                ->all();

            if (empty($streamIds)) {
                return ['success' => true, 'triggered_count' => 0, 'stream_ids' => []];
            }

            $triggered = [];
            foreach ($streamIds as $streamId) {
                if ($this->triggerFailover($streamId)) {
                    $triggered[] = $streamId;
                }
            }

            return [
                'success' => true,
                'triggered_count' => count($triggered),
                'stream_ids' => $triggered,
            ];
        } catch (Exception $e) {
            Log::error('Error triggering failover for channel', [
                'channel_id' => $channelId,
                'exception_class' => $e::class,
                'exception_code' => $e->getCode(),
            ]);

            return ['success' => false, 'triggered_count' => 0, 'stream_ids' => [], 'error' => $e->getMessage()];
        }
    }

    /**
     * Whether the external proxy still has the given stream (it removes streams once idle).
     */
    public function streamExists(string $streamId): bool
    {
        if (empty($this->apiBaseUrl)) {
            return false;
        }

        try {
            return Http::timeout(5)->acceptJson()
                ->withHeaders($this->apiToken ? [
                    'X-API-Token' => $this->apiToken,
                ] : [])
                ->get($this->apiBaseUrl.'/streams/'.$streamId)
                ->successful();
        } catch (Exception $e) {
            Log::warning('Error checking proxy stream', [
                'stream_id' => $streamId,
                'exception_class' => $e::class,
                'exception_code' => $e->getCode(),
            ]);

            return false;
        }
    }

    /**
     * Delete/stop a stream on the external proxy (used by the Filament UI).
     * Returns true on success.
     */
    public function stopStream(string $streamId): bool
    {
        if (empty($this->apiBaseUrl)) {
            Log::warning('M3U Proxy base URL not configured');

            return false;
        }

        try {
            $endpoint = $this->apiBaseUrl.'/streams/'.$streamId;
            $response = Http::timeout(10)->acceptJson()
                ->withHeaders($this->apiToken ? [
                    'X-API-Token' => $this->apiToken,
                ] : [])
                ->delete($endpoint);

            if ($response->successful()) {
                Log::debug('Stream stopped successfully', [
                    'stream_id' => $streamId,
                    'status_code' => $response->status(),
                ]);

                return true;
            }

            Log::warning('Failed to stop stream', [
                'stream_id' => $streamId,
                'status_code' => $response->status(),
            ]);

            return false;
        } catch (Exception $e) {
            Log::error('Error stopping stream', [
                'stream_id' => $streamId,
                'exception_class' => $e::class,
                'exception_code' => $e->getCode(),
            ]);

            return false;
        }
    }

    /**
     * Fetch active streams from external proxy server API.
     * Returns array with 'success', 'streams', and optional 'error' keys.
     */
    public function fetchActiveStreams(): array
    {
        if (empty($this->apiBaseUrl)) {
            return [
                'success' => false,
                'error' => 'M3U Proxy base URL is not configured',
                'streams' => [],
            ];
        }

        try {
            $endpoint = $this->apiBaseUrl.'/streams';
            $response = Http::connectTimeout(2)
                ->timeout(3)
                ->retry(2, 100, fn (Exception $e) => $e instanceof ConnectionException, throw: false)
                ->acceptJson()
                ->withHeaders($this->apiToken ? [
                    'X-API-Token' => $this->apiToken,
                ] : [])
                ->get($endpoint);
            if ($response->successful()) {
                $data = $response->json() ?: [];

                // Need to filter out streams not owned by this user
                $playlistUuids = auth()->user()->getAllPlaylistUuids();
                $streams = array_filter($data['streams'] ?? [], function ($stream) use ($playlistUuids) {
                    return isset($stream['metadata']['playlist_uuid']) && in_array($stream['metadata']['playlist_uuid'], $playlistUuids);
                });

                // The callback URL carries the shared proxy token (withCallbackToken()), and
                // these streams are shown to their user
                $streams = array_map(function (array $stream): array {
                    if (isset($stream['failover_resolver_url'])) {
                        $stream['failover_resolver_url'] = strtok($stream['failover_resolver_url'], '?');
                    }

                    return $stream;
                }, $streams);

                return [
                    'success' => true,
                    'streams' => $streams ?? [],
                    'total' => count($streams) ?? 0,
                ];
            }

            Log::warning('Failed to fetch active streams from m3u-proxy: HTTP '.$response->status());

            return [
                'success' => false,
                'error_category' => 'http',
                'error' => 'M3U Proxy returned HTTP '.$response->status(),
                'streams' => [],
            ];
        } catch (ConnectionException $e) {
            Log::warning('m3u-proxy connection error', [
                'operation' => 'fetch_streams',
                'exception_class' => $e::class,
                'exception_code' => $e->getCode(),
            ]);

            return [
                'success' => false,
                'error_category' => 'connection',
                'error' => 'M3U Proxy unreachable (timeout or connection refused)',
                'streams' => [],
            ];
        } catch (Exception $e) {
            Log::warning('Unexpected error fetching active streams from m3u-proxy', [
                'exception_class' => $e::class,
                'exception_code' => $e->getCode(),
            ]);

            return [
                'success' => false,
                'error_category' => 'unknown',
                'error' => 'Unexpected error fetching streams: '.$e->getMessage(),
                'streams' => [],
            ];
        }
    }

    /**
     * Fetch active clients from external proxy server API.
     * Returns array with 'success', 'clients', and optional 'error' keys.
     */
    public function fetchActiveClients(): array
    {
        if (empty($this->apiBaseUrl)) {
            return [
                'success' => false,
                'error' => 'M3U Proxy base URL is not configured',
                'clients' => [],
            ];
        }

        try {
            $endpoint = $this->apiBaseUrl.'/clients';
            $response = Http::connectTimeout(2)
                ->timeout(3)
                ->retry(2, 100, fn (Exception $e) => $e instanceof ConnectionException, throw: false)
                ->acceptJson()
                ->withHeaders($this->apiToken ? [
                    'X-API-Token' => $this->apiToken,
                ] : [])
                ->get($endpoint);
            if ($response->successful()) {
                $data = $response->json() ?: [];

                return [
                    'success' => true,
                    'clients' => $data['clients'] ?? [],
                    'total_clients' => $data['total_clients'] ?? 0,
                ];
            }

            Log::warning('Failed to fetch active clients from m3u-proxy: HTTP '.$response->status());

            return [
                'success' => false,
                'error_category' => 'http',
                'error' => 'M3U Proxy returned HTTP '.$response->status(),
                'clients' => [],
            ];
        } catch (ConnectionException $e) {
            Log::warning('m3u-proxy connection error', [
                'operation' => 'fetch_clients',
                'exception_class' => $e::class,
                'exception_code' => $e->getCode(),
            ]);

            return [
                'success' => false,
                'error_category' => 'connection',
                'error' => 'M3U Proxy unreachable (timeout or connection refused)',
                'clients' => [],
            ];
        } catch (Exception $e) {
            Log::warning('Unexpected error fetching active clients from m3u-proxy', [
                'exception_class' => $e::class,
                'exception_code' => $e->getCode(),
            ]);

            return [
                'success' => false,
                'error_category' => 'unknown',
                'error' => 'Unexpected error fetching clients: '.$e->getMessage(),
                'clients' => [],
            ];
        }
    }

    /**
     * Fetch active broadcasts (network broadcasts) from the proxy server API.
     * Returns array with 'success', 'broadcasts', and optional 'error' keys.
     */
    public function fetchBroadcasts(): array
    {
        if (empty($this->apiBaseUrl)) {
            return [
                'success' => false,
                'error' => 'M3U Proxy base URL is not configured',
                'broadcasts' => [],
            ];
        }

        try {
            $endpoint = $this->apiBaseUrl.'/broadcast';
            $response = Http::connectTimeout(2)
                ->timeout(3)
                ->retry(2, 100, fn (Exception $e) => $e instanceof ConnectionException, throw: false)
                ->acceptJson()
                ->withHeaders($this->apiToken ? [
                    'X-API-Token' => $this->apiToken,
                ] : [])
                ->get($endpoint);

            if ($response->successful()) {
                $data = $response->json() ?: [];

                // Only include broadcasts for networks or DVR recordings owned by the current user
                $userNetworkUuids = Network::where('user_id', auth()->id())->pluck('uuid')->toArray();
                $userDvrUuids = DvrRecording::where('user_id', auth()->id())->pluck('uuid')->toArray();

                $broadcasts = array_filter($data['broadcasts'] ?? [], fn ($b) => isset($b['network_id']) && (in_array($b['network_id'], $userNetworkUuids) || in_array($b['network_id'], $userDvrUuids)));

                return [
                    'success' => true,
                    'broadcasts' => array_values($broadcasts),
                    'count' => count($broadcasts),
                ];
            }

            Log::warning('Failed to fetch broadcasts from m3u-proxy: HTTP '.$response->status());

            return [
                'success' => false,
                'error_category' => 'http',
                'error' => 'M3U Proxy returned HTTP '.$response->status(),
                'broadcasts' => [],
            ];
        } catch (ConnectionException $e) {
            Log::warning('m3u-proxy connection error', [
                'operation' => 'fetch_broadcasts',
                'exception_class' => $e::class,
                'exception_code' => $e->getCode(),
            ]);

            return [
                'success' => false,
                'error_category' => 'connection',
                'error' => 'M3U Proxy unreachable (timeout or connection refused)',
                'broadcasts' => [],
            ];
        } catch (Exception $e) {
            Log::warning('Unexpected error fetching broadcasts from m3u-proxy', [
                'exception_class' => $e::class,
                'exception_code' => $e->getCode(),
            ]);

            return [
                'success' => false,
                'error_category' => 'unknown',
                'error' => 'Unexpected error fetching broadcasts: '.$e->getMessage(),
                'broadcasts' => [],
            ];
        }
    }

    /**
     * Stop a running network broadcast on the proxy. Returns true on success.
     */
    public function stopBroadcast(string $networkId): bool
    {
        if (empty($this->apiBaseUrl)) {
            Log::warning('M3U Proxy base URL not configured');

            return false;
        }

        try {
            $endpoint = $this->apiBaseUrl.'/broadcast/'.rawurlencode($networkId).'/stop';
            $response = Http::timeout(10)->acceptJson()
                ->withHeaders($this->apiToken ? [
                    'X-API-Token' => $this->apiToken,
                ] : [])
                ->post($endpoint);

            if ($response->successful()) {
                Log::debug('Broadcast stopped successfully', [
                    'network_id' => $networkId,
                    'status_code' => $response->status(),
                ]);

                // Always update local state
                $network = Network::where('uuid', $networkId)->first();
                if ($network) {
                    $network->update([
                        'broadcast_started_at' => null,
                        'broadcast_pid' => null,
                        'broadcast_programme_id' => null,
                        'broadcast_initial_offset_seconds' => null,
                        'broadcast_requested' => false,
                        // Reset sequences on explicit stop - next start will be a fresh broadcast
                        'broadcast_segment_sequence' => 0,
                        'broadcast_discontinuity_sequence' => 0,
                        // Reset retry tracking
                        'broadcast_fail_count' => 0,
                        'broadcast_last_exit_code' => null,
                        'broadcast_restart_locked' => false,
                        'broadcast_transcode_session_id' => null,
                    ]);
                }

                return true;
            }

            Log::warning('Failed to stop broadcast', [
                'network_id' => $networkId,
                'status_code' => $response->status(),
            ]);

            return false;
        } catch (Exception $e) {
            Log::error('Error stopping broadcast', [
                'network_id' => $networkId,
                'exception_class' => $e::class,
                'exception_code' => $e->getCode(),
            ]);

            return false;
        }
    }

    /**
     * Create or update a stream on the m3u-proxy API.
     * Returns the stream ID.
     *
     * @param  string  $url  Primary stream URL
     * @param  bool|array  $failovers  Whether to enable failover URLs, or array of failover URLs
     * @param  string|null  $userAgent  Custom user agent
     * @param  array|null  $headers  Custom headers to send with the stream request
     * @param  array|null  $metadata  Additional metadata (e.g. ['id' => 123, 'type' => 'channel'])
     * @param  int|null  $ownerId  The user whose stream it is, who decides the addresses it may reach
     * @return string Stream ID
     *
     * @throws Exception when API request fails
     */
    protected function createStream(
        string $url,
        bool|array $failovers = false,
        ?string $userAgent = null,
        ?array $headers = [],
        ?array $metadata = [],
        bool $normalizeLiveOutput = false,
        ?int $ownerId = null,
    ): string {
        try {
            $endpoint = $this->apiBaseUrl.'/streams';

            // Build the payload for direct streaming
            $payload = [
                'url' => $url,
                'metadata' => $metadata,
            ];

            if ($normalizeLiveOutput) {
                $payload['normalize_live_output'] = true;
                $payload['normalization_encoder'] = $this->normalizationEncoder();
            }

            // Handle strict_live_ts flag if set in metadata
            if ($metadata['strict_live_ts'] ?? false) {
                $payload['strict_live_ts'] = true;
                unset($metadata['strict_live_ts']);
            }

            // Handle use_sticky_session flag if set in metadata
            if ($metadata['use_sticky_session'] ?? false) {
                $payload['use_sticky_session'] = true;
                unset($metadata['use_sticky_session']);
            }

            $this->applyGlobalStreamSettings($payload);

            $failovers = $this->holdToOwner($payload, $url, $failovers, $ownerId);

            // If using failovers, provide the callback URL for smart failover handling, or list of URLs
            if ($failovers) {
                if (is_array($failovers)) {
                    $payload['failover_urls'] = $failovers;
                } else {
                    // Include the failover resolver URL for smart failover handling
                    $payload['failover_resolver_url'] = $this->getFailoverResolverUrl();
                }
            }

            // Add user agent if provided
            if (! empty($userAgent)) {
                $payload['user_agent'] = $userAgent;
            }

            // Add custom headers if provided
            if (! empty($headers)) {
                // Need to return as key => value pairs, where `header` is key and `value` is value
                foreach ($headers as $h) {
                    if (is_array($h) && isset($h['header'])) {
                        $key = $h['header'];
                        $val = $h['value'] ?? null;
                        $normalized[$key] = $val;
                    }
                }
                if (! empty($normalized)) {
                    $payload['headers'] = $normalized;
                }
            }

            $response = Http::timeout(10)
                ->acceptJson()
                ->withHeaders($this->apiToken ? [
                    'X-API-Token' => $this->apiToken,
                ] : [])->post($endpoint, $payload);

            if ($response->successful()) {
                $data = $response->json();

                if (isset($data['stream_id'])) {
                    Log::debug('m3u-proxy stream created/updated successfully', [
                        'stream_id' => $data['stream_id'],
                        'channel_id' => $metadata['channel_id'] ?? $metadata['id'] ?? null,
                        'episode_id' => $metadata['episode_id'] ?? null,
                        'playlist_uuid' => $metadata['playlist_uuid'] ?? null,
                        'profile_id' => $metadata['profile_id'] ?? null,
                        'provider_profile_id' => $metadata['provider_profile_id'] ?? null,
                        'status_code' => $response->status(),
                    ]);

                    return $data['stream_id'];
                }

                throw new Exception('Stream ID not found in API response');
            }

            throw new Exception('Failed to create stream: '.$response->body());
        } catch (Exception $e) {
            Log::error('Error creating/updating stream on m3u-proxy', [
                'channel_id' => $metadata['channel_id'] ?? $metadata['id'] ?? null,
                'episode_id' => $metadata['episode_id'] ?? null,
                'playlist_uuid' => $metadata['playlist_uuid'] ?? null,
                'profile_id' => $metadata['profile_id'] ?? null,
                'provider_profile_id' => $metadata['provider_profile_id'] ?? null,
                'exception_class' => $e::class,
                'exception_code' => $e->getCode(),
            ]);
            throw $e;
        }
    }

    /**
     * Hold a stream to the addresses its owner may reach: refused when its URL isn't one,
     * without the failovers that aren't, and with the limit passed on for the redirects the
     * proxy follows.
     *
     * @param  array<string, mixed>  $payload
     * @return bool|array<int, string> The failovers left
     *
     * @throws InvalidArgumentException when the URL is refused
     */
    private function holdToOwner(array &$payload, string $url, bool|array $failovers, ?int $ownerId): bool|array
    {
        $origins = PrivateNetworkGuard::streamOrigins($ownerId);
        if ($origins === null) {
            return $failovers;
        }

        if (! PrivateNetworkGuard::streamSourceAllowed($url, $origins)) {
            throw new InvalidArgumentException(PrivateNetworkGuard::privateAddressRefusal());
        }

        $payload['private_origins'] = $origins;

        return is_array($failovers)
            ? array_values(array_filter($failovers, fn (string $failover): bool => PrivateNetworkGuard::streamSourceAllowed($failover, $origins)))
            : $failovers;
    }

    /**
     * Register an arbitrary, already-resolved upstream URL with the proxy and return the
     * public URL a client should be redirected to. For callers outside the playlist/channel
     * system (e.g. NetworkStreamController) that already have a real, fetchable source URL
     * plus any auth headers it needs, and just want the proxy to relay bytes instead of
     * doing it themselves with PHP-side curl.
     *
     * @param  array<int, array{header: string, value: string}>  $headers
     */
    public function createDirectStreamUrl(
        string $url,
        array $headers = [],
        ?string $userAgent = null,
        string $format = 'raw',
        array $metadata = [],
        ?int $ownerId = null,
    ): string {
        $streamId = $this->createStream($url, false, $userAgent, $headers, $metadata, ownerId: $ownerId);

        return $this->buildProxyUrl($streamId, $format);
    }

    /**
     * Create a transcoded stream via the m3u-proxy transcoding API
     *
     * @param  string  $url  The stream URL to transcode
     * @param  StreamProfile  $profile  The transcoding profile to use
     * @param  bool|array  $failovers  Whether to enable failover URLs, or array of failover URLs
     * @param  string|null  $userAgent  Optional user agent
     * @param  array|null  $headers  Custom headers to send with the stream request
     * @param  array|null  $metadata  Stream metadata
     * @param  int|null  $ownerId  The user whose stream it is, who decides the addresses it may reach
     * @return string The transcoded stream ID
     *
     * @throws Exception when API returns an error
     */
    protected function createTranscodedStream(
        string $url,
        StreamProfile $profile,
        bool|array $failovers = false,
        ?string $userAgent = null,
        ?array $headers = [],
        ?array $metadata = [],
        ?int $ownerId = null,
    ): string {
        try {
            $endpoint = $this->apiBaseUrl.'/transcode';

            // Build the payload for transcoding
            if ($profile->isResolver()) {
                // Resolver backend (streamlink / yt-dlp) — pass resolver fields, not FFmpeg profile
                $payload = [
                    'url' => $url,
                    'resolver' => $profile->backend,
                    'resolver_args' => $profile->args ?? '',
                    'cookies_path' => $profile->cookies_path ?: null,
                    'metadata' => $metadata,
                ];
            } else {
                // FFmpeg backend — pass profile template/name as before
                $payload = [
                    'url' => $url,
                    'profile' => $profile->getProfileIdentifier(),
                    // Only an admin's FFmpeg arguments may name files on the proxy's host
                    'restrict_profile' => ! $profile->user?->isAdmin(),
                    'metadata' => $metadata,
                ];
            }

            // Handle strict_live_ts flag if set in metadata
            if ($metadata['strict_live_ts'] ?? false) {
                $payload['strict_live_ts'] = true;
                unset($metadata['strict_live_ts']);
            }

            // Handle use_sticky_session flag if set in metadata
            if ($metadata['use_sticky_session'] ?? false) {
                $payload['use_sticky_session'] = true;
                unset($metadata['use_sticky_session']);
            }

            $this->applyGlobalStreamSettings($payload);

            $failovers = $this->holdToOwner($payload, $url, $failovers, $ownerId);

            // If using failovers, provide the callback URL for smart failover handling, or list of URLs
            if ($failovers) {
                if (is_array($failovers)) {
                    $payload['failover_urls'] = $failovers;
                } else {
                    // Include the failover resolver URL for smart failover handling
                    $payload['failover_resolver_url'] = $this->getFailoverResolverUrl();
                }
            }

            // Add user agent if provided
            if (! empty($userAgent)) {
                $payload['user_agent'] = $userAgent;
            }

            // Add custom headers if provided
            if (! empty($headers)) {
                // Need to return as key => value pairs, where `header` is key and `value` is value
                foreach ($headers as $h) {
                    if (is_array($h) && isset($h['header'])) {
                        $key = $h['header'];
                        $val = $h['value'] ?? null;
                        $normalized[$key] = $val;
                    }
                }
                if (! empty($normalized)) {
                    $payload['headers'] = $normalized;
                }
            }

            // Always add profile variables for FFmpeg template substitution
            // Even custom FFmpeg templates may contain placeholders that need substitution
            $profileVars = $profile->getTemplateVariables();
            if (! empty($profileVars)) {
                $payload['profile_variables'] = $profileVars;
            }

            $response = Http::timeout(10)->acceptJson()
                ->withHeaders(array_filter([
                    'X-API-Token' => $this->apiToken,
                    'Content-Type' => 'application/json',
                ]))
                ->post($endpoint, $payload);

            if ($response->successful()) {
                $data = $response->json();

                if (isset($data['stream_id'])) {
                    Log::debug('Created transcoded stream on m3u-proxy', [
                        'stream_id' => $data['stream_id'],
                        'format' => $profile->format,
                        'channel_id' => $metadata['channel_id'] ?? $metadata['id'] ?? null,
                        'episode_id' => $metadata['episode_id'] ?? null,
                        'playlist_uuid' => $metadata['playlist_uuid'] ?? null,
                        'profile_id' => $profile->id,
                        'provider_profile_id' => $metadata['provider_profile_id'] ?? null,
                        'status_code' => $response->status(),
                    ]);

                    return $data['stream_id'];
                }

                throw new Exception('Stream ID not found in transcoding API response');
            }

            throw new Exception('Failed to create transcoded stream: '.$response->body());
        } catch (Exception $e) {
            Log::error('Error creating transcoded stream on m3u-proxy', [
                'channel_id' => $metadata['channel_id'] ?? $metadata['id'] ?? null,
                'episode_id' => $metadata['episode_id'] ?? null,
                'playlist_uuid' => $metadata['playlist_uuid'] ?? null,
                'profile_id' => $profile->id,
                'profile_name' => $profile->name,
                'provider_profile_id' => $metadata['provider_profile_id'] ?? null,
                'exception_class' => $e::class,
                'exception_code' => $e->getCode(),
            ]);
            throw $e;
        }
    }

    /**
     * Apply the global failover settings from GeneralSettings (silence detection and
     * same-URL retry on a silent close) to a stream creation payload.
     *
     * @param  array<string, mixed>  $payload
     */
    protected function applyGlobalStreamSettings(array &$payload): void
    {
        try {
            $generalSettings = app(GeneralSettings::class);
            if ($generalSettings->enable_silence_detection) {
                $payload['enable_silence_detection'] = true;
                $payload['silence_threshold_db'] = $generalSettings->silence_threshold_db ?? -50.0;
                $payload['silence_duration'] = $generalSettings->silence_duration ?? 3.0;
                $payload['silence_check_interval'] = $generalSettings->silence_check_interval ?? 10.0;
                $payload['silence_failover_threshold'] = $generalSettings->silence_failover_threshold ?? 3;
                $payload['silence_monitoring_grace_period'] = $generalSettings->silence_monitoring_grace_period ?? 15.0;
            }
            $payload['silent_close_retry_window'] = $generalSettings->silent_close_retry_enabled
                ? max(0, (int) ($generalSettings->silent_close_retry_window ?? 60))
                : 0;
        } catch (Exception $e) {
        }
    }

    /**
     * Build the transcoded stream URL for a given stream ID
     *
     * @param  string  $streamId  The stream ID returned from transcoding API
     * @param  string  $format  The desired format (default 'ts' for MPEG-TS)
     * @param  string|null  $username  Optional Xtream username for client tracking
     * @return string The stream URL
     */
    protected function buildTranscodeStreamUrl(string $streamId, $format = 'ts', ?string $username = null): string
    {
        // Transcode route is the same logic as direct now
        return $this->buildProxyUrl($streamId, $format, $username);
    }

    /**
     * Extract a User-Agent / header overrides from a channel's `#EXTVLCOPT:` and `#KODIPROP:`
     * tags (captured at M3U import into `channels.extvlcopt` / `channels.kodidrop`), so the
     * proxy's upstream fetch carries what the source M3U specified for this specific channel.
     * Recognizes `#EXTVLCOPT:http-user-agent` / `http-referrer` / `http-origin` / `http-cookie`,
     * and `#KODIPROP:inputstream.adaptive.stream_headers` (a `Key1=Val1&Key2=Val2` string used
     * by Kodi's inputstream.adaptive, commonly carrying Referer/Origin/Cookie/User-Agent).
     * KODIPROP wins over EXTVLCOPT for the same header since it's the more complete convention.
     *
     * @return array{0: ?string, 1: array<int, array{header: string, value: string}>}
     */
    protected function resolveChannelHeaderOverrides(Channel $channel): array
    {
        $userAgent = null;
        $headers = [];

        foreach ($channel->extvlcopt ?? [] as $opt) {
            $key = strtolower($opt['key'] ?? '');
            $value = $opt['value'] ?? null;
            if ($value === null || $value === '') {
                continue;
            }
            match ($key) {
                'http-user-agent' => $userAgent = $value,
                'http-referrer', 'http-referer' => $headers['Referer'] = $value,
                'http-origin' => $headers['Origin'] = $value,
                'http-cookie' => $headers['Cookie'] = $value,
                default => null,
            };
        }

        foreach ($channel->kodidrop ?? [] as $prop) {
            $key = strtolower($prop['key'] ?? '');
            $value = $prop['value'] ?? null;
            if ($key !== 'inputstream.adaptive.stream_headers' || $value === null || $value === '') {
                continue;
            }
            parse_str(str_replace('&amp;', '&', $value), $parsedHeaders);
            foreach ($parsedHeaders as $headerName => $headerValue) {
                if (strtolower((string) $headerName) === 'user-agent') {
                    $userAgent = $headerValue;
                } else {
                    $headers[$headerName] = $headerValue;
                }
            }
        }

        return [
            $userAgent,
            collect($headers)->map(fn ($value, $header) => ['header' => $header, 'value' => $value])->values()->all(),
        ];
    }

    /**
     * If the given URL points at one of this app's own API-key-hiding media-server proxy
     * routes (MediaServerProxyController's `/media-server/*`, `/webdav-media/*`, or
     * `/aiostreams-media/*`), resolve it to the real upstream URL (and any auth headers it
     * needs) so the m3u-proxy service fetches Plex/Emby/Jellyfin/WebDAV/AIOStreams directly
     * instead of looping back through this app's PHP curl relay for the full duration of
     * playback. Never expose the resolved URL to an external client — it's only safe to use
     * here because the proxy's fetch is server-side. Local media has no HTTP source and is
     * intentionally left unresolved.
     *
     * Only a URL carrying the route's own valid signature is resolved, so this grants
     * nothing the PHP relay route would refuse. Matching on the path alone let any user
     * type a channel URL such as http://anything/webdav-media/1/stream/{path} and have the
     * proxy fetch another user's media server with its stored credentials
     * (GHSA-h853-4wfw-63wv).
     *
     * @return array{url: string, headers: array<int, array{header: string, value: string}>}|null
     */
    protected function resolveMediaServerUpstreamUrl(?string $url): ?array
    {
        if (empty($url)) {
            return null;
        }

        $path = parse_url($url, PHP_URL_PATH) ?? '';

        if (preg_match('#/aiostreams-media/(\d+)/(channel|episode|live)/([^/]+)/stream$#', $path, $matches)) {
            if (! $this->hasValidRouteSignature($url, $matches[0], ['proxy', 'client_id'])) {
                return null;
            }

            $integration = MediaServerIntegration::find((int) $matches[1]);
            if (! $integration || ! $integration->enabled || $integration->type !== 'aiostreams') {
                return null;
            }

            $resolvedUrl = match ($matches[2]) {
                'channel' => Channel::withoutGlobalScope(ExcludeAioFailoverClonesScope::class)
                    ->where('id', (int) $matches[3])
                    ->where('aio_integration_id', $integration->id)
                    ->first()?->movie_data['aiostreams']['resolved_url'] ?? null,
                'episode' => Episode::withoutGlobalScope(ExcludeAioFailoverClonesScope::class)
                    ->where('id', (int) $matches[3])
                    ->whereHas('series', fn ($query) => $query->where('aio_integration_id', $integration->id))
                    ->first()?->info['aiostreams']['resolved_url'] ?? null,
                'live' => Cache::get(MediaServerProxyController::aioStreamsLiveCacheKey($integration->id, $matches[3])),
            };

            if (
                ! is_string($resolvedUrl)
                || ! filter_var($resolvedUrl, FILTER_VALIDATE_URL)
                || ! in_array(parse_url($resolvedUrl, PHP_URL_SCHEME), ['http', 'https'], true)
            ) {
                return null;
            }

            return ['url' => $resolvedUrl, 'headers' => []];
        }

        if (preg_match('#/media-server/(\d+)/stream/([^/.]+)\.([a-zA-Z0-9]+)$#', $path, $matches)) {
            if (! $this->hasValidRouteSignature($url, $matches[0])) {
                return null;
            }

            $integration = MediaServerIntegration::find((int) $matches[1]);
            if (! $integration || ! $integration->enabled) {
                return null;
            }

            $directUrl = MediaServerService::make($integration)->getDirectStreamUrl(request(), $matches[2], $matches[3]);

            return empty($directUrl) ? null : ['url' => $directUrl, 'headers' => []];
        }

        if (preg_match('#/webdav-media/(\d+)/stream/([^/]+)$#', $path, $matches)) {
            if (! $this->hasValidRouteSignature($url, $matches[0])) {
                return null;
            }

            $integration = MediaServerIntegration::find((int) $matches[1]);
            if (! $integration || ! $integration->enabled || $integration->type !== 'webdav') {
                return null;
            }

            $filePath = base64_decode($matches[2]);
            if (! $filePath) {
                return null;
            }

            $protocol = $integration->ssl ? 'https' : 'http';
            $baseUrl = "{$protocol}://{$integration->host}";
            if ($integration->port && ! in_array((int) $integration->port, [80, 443], true)) {
                $baseUrl .= ":{$integration->port}";
            }

            $encodedPath = implode('/', array_map('rawurlencode', explode('/', $filePath)));
            $fileUrl = rtrim($baseUrl, '/').'/'.ltrim($encodedPath, '/');

            if (! PrivateNetworkGuard::serverUrlAllowed($integration, $fileUrl)) {
                return null;
            }

            $headers = [];
            if ($integration->webdav_username && $integration->webdav_password) {
                $headers[] = [
                    'header' => 'Authorization',
                    'value' => 'Basic '.base64_encode("{$integration->webdav_username}:{$integration->webdav_password}"),
                ];
            }

            return ['url' => $fileUrl, 'headers' => $headers];
        }

        return null;
    }

    /**
     * Whether the URL carries a valid relative signature for the route at $routePath, the
     * same check ValidateSignature::relative() makes on the route itself. The route path is
     * taken from the match rather than the whole URL path, since the proxy base URL these
     * URLs start with may add a path prefix the signature does not cover.
     *
     * @param  array<int, string>  $ignoreQuery
     */
    private function hasValidRouteSignature(string $url, string $routePath, array $ignoreQuery = []): bool
    {
        $query = parse_url($url, PHP_URL_QUERY);
        if (! is_string($query) || $query === '') {
            return false;
        }

        return URL::hasValidRelativeSignature(Request::create($routePath.'?'.$query), $ignoreQuery);
    }

    /**
     * Build the proxy URL for a given stream ID.
     * Uses the configured proxy format (HLS or direct stream).
     *
     * @return string The full proxy URL
     */
    protected function buildProxyUrl(string $streamId, $format = 'hls', ?string $username = null): string
    {
        $url = $this->buildStreamUrl($this->getPublicUrl(), $streamId, $format);

        // Append trace parameters if provided
        return $this->appendProxyTraceParams($url, $username);
    }

    /**
     * Build a stream's URL for its output format under the given proxy base URL.
     */
    private function buildStreamUrl(string $baseUrl, string $streamId, ?string $format): string
    {
        return match ($format) {
            // HLS format: /hls/{stream_id}/playlist.m3u8
            'hls', 'm3u8' => $baseUrl.'/hls/'.$streamId.'/playlist.m3u8',
            // DASH format: /dash/{stream_id}/manifest.mpd
            'mpd', 'dash' => $baseUrl.'/dash/'.$streamId.'/manifest.mpd',
            // Direct stream format: /stream/{stream_id}
            default => $baseUrl.'/stream/'.$streamId,
        };
    }

    /**
     * Append traceability parameters to a proxy URL.
     * Adds username as query parameter for client tracking.
     *
     * @param  string  $url  The base proxy URL
     * @param  string|null  $username  Optional Xtream username for client tracking
     * @return string URL with appended trace parameters
     */
    protected function appendProxyTraceParams(string $url, ?string $username = null): string
    {
        if (! $username) {
            return $url;
        }

        $separator = parse_url($url, PHP_URL_QUERY) ? '&' : '?';

        return $url.$separator.http_build_query(['username' => $username]);
    }

    /**
     * Only raw live MPEG-TS inputs are supported. Extensionless IPTV endpoints are
     * allowed, but opting in still requires the operator to verify MPEG-TS codecs.
     */
    private function isNormalizableLiveChannel(Channel $channel, ?string $url): bool
    {
        return $channel->is_vod === false && in_array(strtolower($this->getFormatFromUrl($url)), ['', 'ts', 'mpegts'], true);
    }

    private function getFormatFromUrl(?string $url): string
    {
        $path = parse_url($url ?? '', PHP_URL_PATH) ?? $url ?? '';
        $format = pathinfo($path, PATHINFO_EXTENSION);

        return $format === 'm3u8' ? 'hls' : $format;
    }

    /**
     * Get the base URL for the m3u-proxy API.
     */
    public function getApiBaseUrl(): string
    {
        return $this->apiBaseUrl;
    }

    public function getApiToken(): ?string
    {
        return $this->apiToken;
    }

    /**
     * Resolve the public-facing URL for the m3u-proxy service.
     *
     * Resolution order:
     * 1. If auto-resolve enabled and we have an HTTP request, compute from request host + root path
     * 2. Explicit config/provided 'm3u_proxy_public_url'
     * 3. Finally, fall back to the APP_URL + /m3u-proxy (built-in reverse proxy route)
     *
     * This method is intentionally run-time (not only at construction) so URLs can be
     * resolved per-request when desired.
     */
    public function getPublicUrl(): string
    {
        // 1) request-time resolution (if explicitly enabled and we are in a HTTP context)
        // Allow the admin setting (GeneralSettings) to control request-time resolution
        if ($this->autoResolve && ! app()->runningInConsole()) {
            try {
                $req = request();
                if ($req) {
                    $host = $req->getSchemeAndHttpHost();

                    // Append root path + /m3u-proxy, which is an NGINX route that
                    // proxies to the m3u-proxy service.
                    return rtrim($host, '/').'/m3u-proxy';
                }
            } catch (Exception $e) {
                // ignore and fall back
            }
        }

        // 2) resolver URL if set - this is the most explicit and reliable method to ensure correct URL resolution
        $publicUrl = config('proxy.m3u_proxy_public_url');
        if (! empty($publicUrl)) {
            return rtrim($publicUrl, '/').'/m3u-proxy';
        }

        // 3) Smart fallback: Use APP_URL + /m3u-proxy if available (works with reverse proxy)
        // This allows the proxy to work without requiring explicit resolver URL configuration.
        // Works automatically in Docker containers with NGINX reverse proxy.
        return ProxyFacade::getBaseUrl().'/m3u-proxy';
    }

    protected function normalizationEncoder(): string
    {
        // Only expose the worker's supported presets; never send arbitrary commands/devices.
        $encoder = app(GeneralSettings::class)->proxy_normalization_encoder;

        return in_array($encoder, ['cpu', 'vaapi', 'qsv'], true) ? $encoder : 'cpu';
    }

    /**
     * Find an existing pooled transcoded stream for the given channel.
     * This allows multiple clients to connect to the same transcoded stream without
     * consuming additional provider connections.
     *
     * Supports cross-provider failover pooling by searching based on the ORIGINAL
     * requested channel, not the actual source channel (which may be a failover).
     *
     * @param  int  $modelId  Original requested channel or episode ID
     * @param  string  $playlistUuid  Original requested playlist UUID
     * @param  int|null  $profileId  StreamProfile ID (transcoding profile)
     * @param  int|null  $providerProfileId  PlaylistProfile ID (provider profile)
     * @param  string  $type  The type of model ('channel' or 'episode') for metadata keys
     * @return string|null Stream ID if found, null otherwise
     */
    protected function findExistingPooledStream(int $modelId, string $playlistUuid, ?int $profileId = null, ?int $providerProfileId = null, string $type = 'channel', bool $normalizeLiveOutput = false): ?string
    {
        try {
            // Query m3u-proxy for streams by ORIGINAL channel ID metadata
            // This enables pooling across different provider failovers
            $endpoint = $this->apiBaseUrl.'/streams/by-metadata';
            $response = Http::timeout(5)->acceptJson()
                ->withHeaders(array_filter([
                    'X-API-Token' => $this->apiToken,
                ]))
                ->get($endpoint, [
                    'field' => 'original_'.$type.'_id',  // Search by original, not actual model ID to enable cross-provider failover pooling
                    'value' => (string) $modelId,
                    'active_only' => true,  // Only return active streams
                ]);

            if (! $response->successful()) {
                return null;
            }

            $data = $response->json();
            $matchingStreams = $data['matching_streams'] ?? [];

            // Find a stream for this channel+playlist+profile
            foreach ($matchingStreams as $stream) {
                $metadata = $stream['metadata'] ?? [];

                // Check if this stream matches our criteria:
                // 1. Same ORIGINAL channel ID (enables cross-provider failover pooling)
                // 2. Same ORIGINAL playlist UUID (enables cross-provider failover pooling)
                // 3. If profileId specified: must be a transcoded stream with matching StreamProfile ID
                //    If profileId is null: must be a direct (non-transcoded) stream
                // 4. Same PlaylistProfile ID (provider profile, if specified)
                // 5. Not a catchup stream (same channel, but a different upstream URL)
                if (($metadata['timeshift'] ?? null) === 'true') {
                    continue;
                }

                $isTranscoded = ($metadata['transcoding'] ?? null) === 'true';
                if ($type === 'channel' && $profileId === null) {
                    $expectedNormalization = false;
                    if ($normalizeLiveOutput) {
                        // Capacity failover may have selected a non-TS or VOD source.
                        // Match creation's effective mode using the pool's actual source,
                        // never the original requested URL. Unknown opt-in sources fail closed.
                        $sourceUrl = $stream['url'] ?? null;
                        if (($metadata['type'] ?? null) !== 'channel'
                            || empty($metadata['id']) || empty($metadata['playlist_uuid'])
                            || ! is_string($sourceUrl) || $sourceUrl === '') {
                            continue;
                        }
                        $sourceChannel = Channel::withoutGlobalScope(ExcludeAioFailoverClonesScope::class)->find($metadata['id']);
                        if (! $sourceChannel || $sourceChannel->is_vod === null) {
                            continue;
                        }
                        $expectedNormalization = $this->isNormalizableLiveChannel($sourceChannel, $sourceUrl);
                    }
                    if ((($metadata['normalize_live_output'] ?? null) === 'true') !== $expectedNormalization) {
                        continue;
                    }
                    // Older normalized pools predate encoder metadata and always used CPU.
                    if ($expectedNormalization && ($metadata['normalization_encoder'] ?? 'cpu') !== $this->normalizationEncoder()) {
                        continue;
                    }
                }
                $transcodingMatch = $profileId !== null
                    ? ($isTranscoded && ($metadata['profile_id'] ?? null) == $profileId)
                    : ! $isTranscoded;

                if (
                    ($metadata['original_'.$type.'_id'] ?? null) == $modelId &&
                    ($metadata['original_playlist_uuid'] ?? null) === $playlistUuid &&
                    $transcodingMatch &&
                    ($providerProfileId === null || ($metadata['provider_profile_id'] ?? null) == $providerProfileId)
                ) {
                    Log::debug('Found existing pooled stream (cross-provider failover support)', [
                        'stream_id' => $stream['stream_id'],
                        'original_'.$type.'_id' => $modelId,
                        'original_playlist_uuid' => $playlistUuid,
                        'actual_'.$type.'_id' => $metadata['id'] ?? null,
                        'actual_playlist_uuid' => $metadata['playlist_uuid'] ?? null,
                        'is_failover' => $metadata['is_failover'] ?? false,
                        'is_transcoded' => $isTranscoded,
                        'profile_id' => $profileId,
                        'provider_profile_id' => $providerProfileId,
                        'client_count' => $stream['client_count'],
                    ]);

                    return $stream['stream_id'];
                }
            }

            return null;
        } catch (Exception $e) {
            Log::warning('Error finding existing pooled stream', [
                'model_id' => $modelId,
                'model_type' => $type,
                'profile_id' => $profileId,
                'provider_profile_id' => $providerProfileId,
                'exception_class' => $e::class,
                'exception_code' => $e->getCode(),
            ]);

            return null;
        }
    }

    /**
     * Internal URL of a live stream the proxy already has open for a channel, for a DVR
     * recording to read from instead of opening its own provider connection.
     *
     * Matches on the channel alone: a stream opened through a custom, merged or alias playlist
     * is tagged with that playlist, but carries the same channel. Untranscoded streams win, so
     * a recording keeps source quality when both kinds are open.
     */
    public function getActiveStreamUrlForChannel(int $channelId): ?string
    {
        try {
            $endpoint = $this->apiBaseUrl.'/streams/by-metadata';
            $response = Http::timeout(5)->acceptJson()
                ->withHeaders(array_filter([
                    'X-API-Token' => $this->apiToken,
                ]))
                ->get($endpoint, [
                    'field' => 'original_channel_id',
                    'value' => (string) $channelId,
                    'active_only' => true,
                ]);

            if (! $response->successful()) {
                return null;
            }

            $streams = collect($response->json('matching_streams') ?? [])
                ->filter(fn (array $stream): bool => ($stream['metadata']['original_channel_id'] ?? null) == $channelId
                    // Catchup plays the same channel, but an earlier programme
                    && ($stream['metadata']['timeshift'] ?? null) !== 'true')
                ->sortBy(fn (array $stream): int => ($stream['metadata']['transcoding'] ?? null) === 'true' ? 1 : 0);

            foreach ($streams as $stream) {
                $format = $this->getActiveStreamFormat($stream);

                // No capture path for DASH, so the recording opens its own connection
                if ($format !== 'mpd' && $format !== 'dash') {
                    return $this->buildStreamUrl($this->getInternalBaseUrl(), $stream['stream_id'], $format);
                }
            }

            return null;
        } catch (Exception $e) {
            Log::warning('Error finding active stream for DVR piggyback: '.$e->getMessage());

            return null;
        }
    }

    /**
     * The output format of a stream listed by the proxy, as its viewers were given it.
     *
     * @param  array<string, mixed>  $stream
     */
    private function getActiveStreamFormat(array $stream): string
    {
        $metadata = $stream['metadata'] ?? [];

        if (($metadata['transcoding'] ?? null) === 'true') {
            return StreamProfile::find($metadata['profile_id'] ?? null)?->format ?? 'ts';
        }

        // Normalized streams are always served as MPEG-TS
        if (($metadata['normalize_live_output'] ?? null) === 'true') {
            return 'ts';
        }

        return ($stream['stream_type'] ?? null) === 'HLS' ? 'hls' : $this->getFormatFromUrl($stream['url'] ?? null);
    }

    /**
     * The API base URL, with a scheme: it may be configured without one (e.g.
     * "m3u-proxy:38085"), and the proxy requires HTTP/HTTPS for stream_url.
     */
    public function getInternalBaseUrl(): string
    {
        $baseUrl = $this->getApiBaseUrl();

        return str_starts_with($baseUrl, 'http://') || str_starts_with($baseUrl, 'https://')
            ? $baseUrl
            : 'http://'.$baseUrl;
    }

    /**
     * Get m3u-proxy server information including configuration and capabilities
     *
     * @return array Array with 'success', 'info', and optional 'error' keys
     */
    public function getProxyInfo(): array
    {
        if (empty($this->apiBaseUrl)) {
            return [
                'success' => false,
                'error' => 'M3U Proxy base URL is not configured',
                'info' => [],
            ];
        }

        try {
            $endpoint = $this->apiBaseUrl.'/info';
            $response = Http::timeout(5)->acceptJson()
                ->withHeaders($this->apiToken ? [
                    'X-API-Token' => $this->apiToken,
                ] : [])
                ->get($endpoint);

            if ($response->successful()) {
                $data = $response->json() ?: [];

                return [
                    'success' => true,
                    'info' => $data,
                ];
            }

            Log::warning('Failed to fetch proxy info from m3u-proxy: HTTP '.$response->status());

            return [
                'success' => false,
                'error' => 'M3U Proxy returned status '.$response->status(),
                'info' => [],
            ];
        } catch (Exception $e) {
            Log::warning('Failed to fetch proxy info from m3u-proxy', [
                'exception_class' => $e::class,
                'exception_code' => $e->getCode(),
            ]);

            return [
                'success' => false,
                'error' => 'Unable to connect to m3u-proxy: '.$e->getMessage(),
                'info' => [],
            ];
        }
    }

    /**
     * Validate and resolve failover URLs for smart failover handling.
     * This is called by m3u-proxy during failover to get a viable failover URL.
     *
     * Uses the same capacity checking logic as getChannelUrl to determine which
     * failover channels have available capacity.
     *
     * @param  int  $channelId  The original channel ID from stream metadata
     * @param  string  $playlistUuid  The original playlist UUID from stream metadata
     * @param  string  $currentUrl  The current URL being used
     * @param  int  $index  The failover index being requested
     * @return array Array with 'next_url' (single best option) and optional 'error' keys
     *
     * The response contains:
     * - next_url: The best failover URL to use (or null if none viable)
     * - error: Optional error message if validation fails
     *
     * This is a lightweight, low-overhead check that uses the same logic as getChannelUrl
     * to prevent wasted connection attempts to playlists that are already at capacity.
     */
    public function resolveFailoverUrl(int $channelId, string $playlistUuid, string $currentUrl, int $index, ?int $statusCode = null): array
    {
        try {
            // Get the original channel to access its failover relationships
            $channel = Channel::findOrFail($channelId);
            $nextUrl = null;
            // Resolve the original stream context by UUID (Playlist / MergedPlaylist / CustomPlaylist / PlaylistAlias)
            $contextPlaylist = ! empty($playlistUuid) ? PlaylistFacade::resolvePlaylistByUuid($playlistUuid) : null;

            // Load fail condition settings
            $settings = app(GeneralSettings::class);
            $failConditionsEnabled = $settings->failover_fail_conditions_enabled ?? false;
            $failConditions = $settings->failover_fail_conditions ?? [];
            $failTimeout = $settings->failover_fail_conditions_timeout ?? 5;

            // Get all failover channels with their relationships
            $failoverChannels = $channel->failoverChannels()
                ->select([
                    'channels.id',
                    'channels.url',
                    'channels.url_custom',
                    'channels.playlist_id',
                    'channels.custom_playlist_id',
                    'channels.user_id',
                ])->get();

            // The proxy's index counts switches, not positions in the list, so it falls behind
            // whenever a candidate is skipped. Advance to the candidate that is actually playing.
            if (! $channel->is_vod && $currentUrl !== '') {
                $failoverChannels->loadMissing(['playlist', 'customPlaylist']);
                $currentIdx = $this->findCurrentFailoverCandidate($failoverChannels, $currentUrl, $index, $contextPlaylist);
                if ($currentIdx !== null) {
                    $index = $currentIdx + 1;
                }
            }

            // If a fail condition status code was received, mark the appropriate playlist as invalid
            if ($failConditionsEnabled && $statusCode && in_array((string) $statusCode, $failConditions, true)) {
                $failedPlaylistUuid = $playlistUuid;
                if (! $channel->is_vod && $index <= 0 && $contextPlaylist instanceof CustomPlaylist
                    && $currentUrl !== '' && PlaylistUrlService::getChannelUrl($channel, $contextPlaylist) === $currentUrl) {
                    // The custom playlist supplies URL context, but backups check the source's cooldown.
                    $sourcePlaylist = $channel->playlist;
                    if ($sourcePlaylist instanceof Playlist) {
                        $failedPlaylistUuid = $sourcePlaylist->uuid;
                    }
                }

                $this->markPlaylistInvalidForFailover($failoverChannels, $failedPlaylistUuid, $index, $statusCode, $failTimeout);
            }

            // Find the first valid failover URL that has capacity
            foreach ($failoverChannels as $idx => $failoverChannel) {
                $failoverPlaylist = $failoverChannel->getEffectivePlaylist();
                if (! $failoverPlaylist) {
                    continue;
                }

                // Before proceeding, see if the failover index is less than the desired index
                if ($idx < $index) {
                    // If the index is higher than the current loop, chances are it has already been attempted, continue to the next...
                    Log::debug('Channel already attempted, skipping', [
                        'channel_id' => $failoverChannel->id,
                        'index' => $idx,
                        'requested_index' => $index,
                    ]);

                    continue;
                }

                // Check if this failover's playlist is marked invalid due to fail conditions
                $invalidExpiresAt = $failConditionsEnabled
                    ? Redis::hget('playlist_invalid', $failoverPlaylist->uuid)
                    : null;
                if ($invalidExpiresAt && now()->timestamp < (int) $invalidExpiresAt) {
                    Log::debug('Failover playlist marked invalid by fail condition, skipping', [
                        'playlist_uuid' => $failoverPlaylist->uuid,
                        'channel_id' => $failoverChannel->id,
                    ]);

                    continue;
                }

                // Get the url
                $url = PlaylistUrlService::getChannelUrl($failoverChannel, $contextPlaylist ?? $failoverPlaylist);

                // Check if the url is the current URL (skip it)
                if ($url === $currentUrl) {
                    Log::debug('Failover URL matches current URL, skipping', [
                        'playlist_uuid' => $failoverPlaylist->uuid,
                        'channel_id' => $failoverChannel->id,
                    ]);

                    continue;
                }

                $origins = PrivateNetworkGuard::streamOrigins($failoverChannel->user_id);
                if (! PrivateNetworkGuard::streamSourceAllowed($url, $origins)) {
                    continue;
                }

                // Check if playlist has capacity limits
                if ($failoverPlaylist->available_streams === 0) {
                    // No limits on this playlist, it's viable
                    $nextUrl = $url;

                    // Break on first url, no need to continue checking Playlist limits
                    break;
                }

                // Check if playlist is at capacity
                $activeStreams = self::getActiveStreamsCountByMetadata('playlist_uuid', $failoverPlaylist->uuid);
                if ($activeStreams < $failoverPlaylist->available_streams) {
                    // Still has capacity, it's viable!
                    $nextUrl = $url;

                    break;
                }

                // At capacity, skip this URL
                Log::debug('Failover URL playlist at capacity, skipping', [
                    'playlist_uuid' => $failoverPlaylist->uuid,
                    'channel_id' => $failoverChannel->id,
                    'active' => $activeStreams,
                    'limit' => $failoverPlaylist->available_streams,
                ]);
            }

            // If the failover chain is exhausted for an AIOStreams-backed channel,
            // asynchronously re-resolve fresh candidates for the *next* playback
            // attempt rather than trying to serve a URL synchronously mid-request.
            if ($nextUrl === null && $channel->aio_integration_id && config('services.aiostreams.enabled', true)) {
                ResolveAioStreamsChannel::dispatch($channel->id);
            }

            // Return the first viable URL as the best option
            return [
                'next_url' => $nextUrl,
            ];
        } catch (Exception $e) {
            Log::warning('Error resolving failover URL', [
                'channel_id' => $channelId,
                'playlist_uuid' => $playlistUuid,
                'failover_index' => $index,
                'status_code' => $statusCode,
                'exception_class' => $e::class,
                'exception_code' => $e->getCode(),
            ]);

            // Return null so the proxy stops retrying instead of looping on the same URL
            return [
                'next_url' => null,
                'error' => $e->getMessage(),
            ];
        }
    }

    /**
     * Episode counterpart to resolveFailoverUrl() — same live-failover validation,
     * scoped to Episode/EpisodeFailover instead of Channel/ChannelFailover.
     *
     * @throws Exception when base URL missing or API returns an error
     */
    public function resolveEpisodeFailoverUrl(int $episodeId, string $playlistUuid, string $currentUrl, int $index, ?int $statusCode = null): array
    {
        try {
            // Get the original episode to access its failover relationships
            $episode = Episode::findOrFail($episodeId);
            $nextUrl = null;
            // Resolve the original stream context by UUID (Playlist / MergedPlaylist / CustomPlaylist / PlaylistAlias)
            $contextPlaylist = ! empty($playlistUuid) ? PlaylistFacade::resolvePlaylistByUuid($playlistUuid) : null;

            // Load fail condition settings
            $settings = app(GeneralSettings::class);
            $failConditionsEnabled = $settings->failover_fail_conditions_enabled ?? false;
            $failConditions = $settings->failover_fail_conditions ?? [];
            $failTimeout = $settings->failover_fail_conditions_timeout ?? 5;

            // Get all failover episodes with their relationships
            $failoverEpisodes = $episode->failoverEpisodes()
                ->select([
                    'episodes.id',
                    'episodes.url',
                    'episodes.playlist_id',
                    'episodes.user_id',
                ])->get();

            // If a fail condition status code was received, mark the appropriate playlist as invalid
            if ($failConditionsEnabled && $statusCode && in_array((string) $statusCode, $failConditions, true)) {
                $this->markPlaylistInvalidForFailover($failoverEpisodes, $playlistUuid, $index, $statusCode, $failTimeout);
            }

            // Find the first valid failover URL that has capacity
            foreach ($failoverEpisodes as $idx => $failoverEpisode) {
                $failoverPlaylist = $failoverEpisode->getEffectivePlaylist();
                if (! $failoverPlaylist) {
                    continue;
                }

                // Before proceeding, see if the failover index is less than the desired index
                if ($idx < $index) {
                    // If the index is higher than the current loop, chances are it has already been attempted, continue to the next...
                    Log::debug('Episode already attempted, skipping', [
                        'episode_id' => $failoverEpisode->id,
                        'index' => $idx,
                        'requested_index' => $index,
                    ]);

                    continue;
                }

                // Check if this failover's playlist is marked invalid due to fail conditions
                $invalidExpiresAt = $failConditionsEnabled
                    ? Redis::hget('playlist_invalid', $failoverPlaylist->uuid)
                    : null;
                if ($invalidExpiresAt && now()->timestamp < (int) $invalidExpiresAt) {
                    Log::debug('Failover playlist marked invalid by fail condition, skipping', [
                        'playlist_uuid' => $failoverPlaylist->uuid,
                        'episode_id' => $failoverEpisode->id,
                    ]);

                    continue;
                }

                // Get the url
                $url = PlaylistUrlService::getEpisodeUrl($failoverEpisode, $contextPlaylist ?? $failoverPlaylist);

                // Check if the url is the current URL (skip it)
                if ($url === $currentUrl) {
                    Log::debug('Failover URL matches current URL, skipping', [
                        'playlist_uuid' => $failoverPlaylist->uuid,
                        'episode_id' => $failoverEpisode->id,
                    ]);

                    continue;
                }

                $origins = PrivateNetworkGuard::streamOrigins($failoverEpisode->user_id);
                if (! PrivateNetworkGuard::streamSourceAllowed($url, $origins)) {
                    continue;
                }

                // Check if playlist has capacity limits
                if ($failoverPlaylist->available_streams === 0) {
                    // No limits on this playlist, it's viable
                    $nextUrl = $url;

                    // Break on first url, no need to continue checking Playlist limits
                    break;
                }

                // Check if playlist is at capacity
                $activeStreams = self::getActiveStreamsCountByMetadata('playlist_uuid', $failoverPlaylist->uuid);
                if ($activeStreams < $failoverPlaylist->available_streams) {
                    // Still has capacity, it's viable!
                    $nextUrl = $url;

                    break;
                }

                // At capacity, skip this URL
                Log::debug('Failover URL playlist at capacity, skipping', [
                    'playlist_uuid' => $failoverPlaylist->uuid,
                    'episode_id' => $failoverEpisode->id,
                    'active' => $activeStreams,
                    'limit' => $failoverPlaylist->available_streams,
                ]);
            }

            // If the failover chain is exhausted for an AIOStreams-backed episode,
            // asynchronously re-resolve fresh candidates for the *next* playback
            // attempt rather than trying to serve a URL synchronously mid-request.
            if ($nextUrl === null && $episode->is_custom && $episode->aio_item_id && config('services.aiostreams.enabled', true)) {
                ResolveAioStreamsEpisode::dispatch($episode->id);
            }

            // Return the first viable URL as the best option
            return [
                'next_url' => $nextUrl,
            ];
        } catch (Exception $e) {
            Log::warning('Error resolving episode failover URL', [
                'episode_id' => $episodeId,
                'playlist_uuid' => $playlistUuid,
                'failover_index' => $index,
                'status_code' => $statusCode,
                'exception_class' => $e::class,
                'exception_code' => $e->getCode(),
            ]);

            // Return null so the proxy stops retrying instead of looping on the same URL
            return [
                'next_url' => null,
                'error' => $e->getMessage(),
            ];
        }
    }

    /**
     * Find the failover candidate whose URL the proxy is currently playing.
     *
     * The candidate playing now can't come before the proxy's index (skipped candidates
     * only push it further along), so the search starts there. That also settles
     * duplicate URLs, since the earliest match at or after the index wins.
     *
     * @return int|null The candidate's key, or null when the current URL isn't a failover candidate (e.g. the primary is playing)
     */
    protected function findCurrentFailoverCandidate(Collection $failoverChannels, string $currentUrl, int $index, mixed $contextPlaylist): ?int
    {
        foreach ($failoverChannels as $idx => $failoverChannel) {
            $failoverPlaylist = $failoverChannel->getEffectivePlaylist();
            if ($idx < $index || ! $failoverPlaylist) {
                continue;
            }

            if (PlaylistUrlService::getChannelUrl($failoverChannel, $contextPlaylist ?? $failoverPlaylist) === $currentUrl) {
                return $idx;
            }
        }

        return null;
    }

    /**
     * Mark the appropriate playlist as invalid based on the failover index.
     *
     * When index <= 0, the original playlist is failing.
     * When index > 0, a failover candidate's playlist is failing — look it up by index
     * in the already-loaded failover collection (Channel or Episode failover models,
     * both expose getEffectivePlaylist()).
     *
     * @param  Collection<int, Channel>|Collection<int, Episode>  $failoverCandidates
     */
    protected function markPlaylistInvalidForFailover(Collection $failoverCandidates, string $playlistUuid, int $index, int $statusCode, int $timeoutMinutes): void
    {
        $expiresAt = now()->addMinutes($timeoutMinutes)->timestamp;

        if ($index <= 0) {
            // The original playlist is failing
            Redis::hset('playlist_invalid', $playlistUuid, $expiresAt);
            Log::info('Marked original playlist as invalid due to fail condition', [
                'playlist_uuid' => $playlistUuid,
                'status_code' => $statusCode,
                'timeout_minutes' => $timeoutMinutes,
            ]);

            return;
        }

        // A failover candidate's playlist is failing — find which one
        try {
            // The previous index (index - 1) is the failover candidate that just failed
            $failedIdx = $index - 1;
            if ($failedIdx >= 0 && $failedIdx < $failoverCandidates->count()) {
                $failedCandidate = $failoverCandidates[$failedIdx];
                $failedPlaylist = $failedCandidate->getEffectivePlaylist();
                if ($failedPlaylist) {
                    Redis::hset('playlist_invalid', $failedPlaylist->uuid, $expiresAt);
                    Log::info('Marked failover playlist as invalid due to fail condition', [
                        'playlist_uuid' => $failedPlaylist->uuid,
                        'candidate_id' => $failedCandidate->id,
                        'failover_index' => $failedIdx,
                        'status_code' => $statusCode,
                        'timeout_minutes' => $timeoutMinutes,
                    ]);
                }
            }
        } catch (Exception $e) {
            Log::warning('Error marking failover playlist as invalid', [
                'failover_index' => $index,
                'status_code' => $statusCode,
                'exception_class' => $e::class,
                'exception_code' => $e->getCode(),
            ]);
        }
    }

    /**
     * Make a request to the proxy service.
     * Send a generic HTTP request to the m3u-proxy API.
     *
     * @param  string  $method  HTTP method (GET, POST, DELETE)
     * @param  string  $endpoint  API endpoint (e.g. '/streams')
     * @param  array  $data  Optional data to send with the request
     */
    public function proxyRequest(string $method, string $endpoint, array $data = [])
    {
        $url = $this->apiBaseUrl.$endpoint;

        $request = Http::timeout(30)
            ->acceptJson();

        if ($this->apiToken) {
            $request->withHeaders([
                'X-API-Token' => $this->apiToken,
            ]);
        }

        return match (strtoupper($method)) {
            'GET' => $request->get($url, $data),
            'POST' => $request->post($url, $data),
            'DELETE' => $request->delete($url, $data),
            default => throw new InvalidArgumentException("Unsupported HTTP method: {$method}"),
        };
    }

    /**
     * Get the HLS URL from the proxy for a network.
     */
    public function getProxyBroadcastHlsUrl(Network $network): string
    {
        return "{$this->getPublicUrl()}/broadcast/{$network->uuid}/live.m3u8";
    }

    /**
     * Get the HLS Segment URL from the proxy for a network.
     */
    public function getProxyBroadcastSegmentUrl(Network $network, string $segment): string
    {
        return "{$this->getPublicUrl()}/broadcast/{$network->uuid}/segment/{$segment}.ts";
    }

    /**
     * Get the proxy URL for an arbitrary broadcast HLS file (segment or sub-playlist)
     * by its already-extensioned filename. Used for subtitle-enabled broadcasts, where
     * the proxy serves .ts/.vtt segments and .m3u8 video/subtitle variant playlists
     * under the same generic endpoint.
     */
    public function getProxyBroadcastFileUrl(Network $network, string $filename): string
    {
        return "{$this->getPublicUrl()}/broadcast/{$network->uuid}/segment/{$filename}";
    }

    /**
     * Get the failover resolver URL for smart failover handling.
     * This URL is passed to m3u-proxy so it can call back to validate failover channels
     * before attempting to stream from them.
     *
     * The m3u-proxy will POST to this endpoint with failover metadata to check if
     * a failover is viable (i.e., the target playlist isn't at capacity).
     *
     * @return string|null The failover resolver endpoint URL, or null if not configured
     */
    public function getFailoverResolverUrl(): ?string
    {
        // Build the failover resolver path
        if (! empty($this->failoverResolverUrl)) {
            // Use the configured failover resolver URL
            return $this->withCallbackToken("$this->failoverResolverUrl/api/m3u-proxy/failover-resolver");
        }

        // If here, return null
        return null;
    }

    /**
     * Get the broadcast callback URL for m3u-proxy to send broadcast events.
     *
     * @return string|null The broadcast callback endpoint URL, or null if not configured
     */
    public function getBroadcastCallbackUrl(): ?string
    {
        if (! empty($this->failoverResolverUrl)) {
            // Use the configured failover resolver URL
            return $this->withCallbackToken("$this->failoverResolverUrl/api/m3u-proxy/broadcast/callback");
        }

        // Build the broadcast callback path
        return $this->withCallbackToken(ProxyFacade::getBaseUrl().'/api/m3u-proxy/broadcast/callback');
    }

    /**
     * Get the DVR broadcast callback URL for m3u-proxy to send recording-lifecycle events.
     *
     * @return string|null The DVR callback endpoint URL, or null if not configured
     */
    public function getDvrCallbackUrl(): ?string
    {
        if (! empty($this->failoverResolverUrl)) {
            return $this->withCallbackToken("$this->failoverResolverUrl/api/dvr/callback");
        }

        return $this->withCallbackToken(ProxyFacade::getBaseUrl().'/api/dvr/callback');
    }

    /**
     * Check that the proxy's webhooks reach M3U Editor: the webhook must be
     * registered with the proxy (registering it now if it isn't), and the
     * proxy must deliver a test event to it. Proxy > Watch History needs
     * this, as it's built from those events.
     *
     * @return array{ok: bool, reason: 'ok'|'not_configured'|'proxy_unreachable'|'not_registered'|'delivery_failed'|'test_failed', message: string}
     */
    public function checkWebhook(bool $registerIfMissing = true): array
    {
        $fail = fn (string $reason, string $message): array => ['ok' => false, 'reason' => $reason, 'message' => $message];

        $webhookUrl = $this->getWebhookUrl();
        if (! $webhookUrl || empty($this->apiBaseUrl)) {
            return $fail('not_configured', __('Set the Resolver URL under Settings > Proxy > Failover & Recovery, the address the proxy uses to reach M3U Editor. Webhooks are sent there.'));
        }

        $request = fn (int $timeout) => Http::timeout($timeout)
            ->acceptJson()
            ->withHeaders($this->apiToken ? ['X-API-Token' => $this->apiToken] : []);

        try {
            $list = $request(5)->get($this->apiBaseUrl.'/webhooks');
        } catch (ConnectionException) {
            return $fail('proxy_unreachable', __('M3U Editor could not reach the proxy.'));
        }

        if (! $list->successful()) {
            return $fail('proxy_unreachable', __('The proxy answered HTTP :status when listing webhooks.', ['status' => $list->status()]));
        }

        $registered = collect($list->json('webhooks', []))->contains('url', $webhookUrl);
        if (! $registered) {
            if ($registerIfMissing) {
                Artisan::call('m3u-proxy:register-webhook');

                return $this->checkWebhook(registerIfMissing: false);
            }

            return $fail('not_registered', __('The webhook isn\'t registered with the proxy, and registering it failed. Check the proxy\'s logs.'));
        }

        try {
            $test = $request(20)->post($this->apiBaseUrl.'/webhooks/test?'.http_build_query(['webhook_url' => $webhookUrl]));
        } catch (ConnectionException) {
            return $fail('proxy_unreachable', __('M3U Editor could not reach the proxy.'));
        }

        if ($test->successful()) {
            return ['ok' => true, 'reason' => 'ok', 'message' => __('The proxy delivered a test event to M3U Editor.')];
        }

        if ($test->status() !== 502) {
            return $fail('test_failed', __('The proxy answered HTTP :status when sending a test event.', ['status' => $test->status()]));
        }

        $port = parse_url($webhookUrl, PHP_URL_PORT);
        $host = parse_url($webhookUrl, PHP_URL_HOST).($port ? ":{$port}" : '');

        return $fail('delivery_failed', __('The proxy couldn\'t deliver a test event to M3U Editor at :host. Check that the proxy can reach that address, and that both use the same API token.', ['host' => $host]));
    }

    /**
     * Get the webhook callback URL for m3u-proxy to send webhook events.
     *
     * @return string|null The webhook callback endpoint URL, or null if not configured
     */
    public function getWebhookUrl(): ?string
    {
        if (! empty($this->failoverResolverUrl)) {
            // Use the configured failover resolver URL
            return $this->withCallbackToken("$this->failoverResolverUrl/api/m3u-proxy/webhooks");
        }

        // Return null if not configured, as webhooks are optional and may not be needed if the resolver URL is not set
        return null;
    }

    /**
     * Append the shared proxy API token as a query parameter so VerifyM3uProxyCallback
     * can authenticate requests the proxy sends back to these URLs. The proxy's outbound
     * HTTP clients for these callbacks don't attach custom headers, so the token has to
     * travel embedded in the URL itself, which the editor fully controls.
     */
    private function withCallbackToken(string $url): string
    {
        if (empty($this->apiToken)) {
            return $url;
        }

        $separator = str_contains($url, '?') ? '&' : '?';

        return $url.$separator.'api_token='.rawurlencode($this->apiToken);
    }

    /**
     * Start a DVR broadcast on the proxy.
     *
     * Uses the proxy's BroadcastManager with dvr_mode=true so all HLS segments
     * are preserved for post-processing. The recording UUID is used as the
     * network_id so it is globally unique and traceable.
     *
     * Returns the network_id (= recording UUID) on success.
     *
     * @param  array<int, string>|null  $origins  The private origins the capture may reach (PrivateNetworkGuard::streamOrigins()). Null is no limit.
     *
     * @throws Exception when the proxy is unreachable or returns an error
     */
    public function startDvrBroadcast(DvrRecording $recording, DvrSetting $setting, string $streamUrl, ?array $origins = null): string
    {
        if (empty($this->apiBaseUrl)) {
            throw new Exception('M3U Proxy base URL is not configured');
        }

        $networkId = $recording->uuid;

        // Record from now (a late start or a resume) to the scheduled end, so a
        // restarted capture doesn't overrun the airing window.
        $durationSeconds = 0;
        if ($recording->scheduled_start && $recording->scheduled_end) {
            // scheduled_end already includes the rule's end-late/finish-early padding,
            // so adding the playlist default again would over-record.
            $startsAt = now()->max($recording->scheduled_start);
            $durationSeconds = max(0, (int) $startsAt->diffInSeconds($recording->scheduled_end, false));
        }

        // When transcoding is enabled the proxy runs FFmpeg for the DVR broadcast
        // (deinterlace + MPEG-2 -> H.264/AAC) so segments land browser-playable and
        // the editor's concat step still only stream-copies. Otherwise the proxy
        // records the source as-is (-c copy).
        $transcode = (bool) $setting->transcode_recordings;

        $payload = [
            'stream_url' => $streamUrl,
            'duration_seconds' => $durationSeconds,
            'dvr_mode' => true,
            'hls_list_size' => 0,
            'transcode' => $transcode,
            'deinterlace' => $transcode,
            'output_dir' => config('proxy.broadcast_temp_dir'),
            'callback_url' => $this->getDvrCallbackUrl(),
            'metadata' => [
                'type' => 'dvr',
                'recording_id' => $recording->uuid,
                'recording_db_id' => (string) $recording->id,
                'title' => $recording->title,
            ],
        ];

        // FFmpeg follows redirects and playlists on the proxy, which holds it to these
        if ($origins !== null) {
            $payload['private_origins'] = $origins;
        }

        $endpoint = $this->apiBaseUrl.'/broadcast/'.rawurlencode($networkId).'/start';
        $response = Http::timeout(10)
            ->acceptJson()
            ->withHeaders($this->apiToken ? ['X-API-Token' => $this->apiToken] : [])
            ->post($endpoint, $payload);

        if (! $response->successful()) {
            throw new Exception("Proxy returned HTTP {$response->status()} starting DVR broadcast: ".$response->body());
        }

        return $networkId;
    }

    /**
     * Network ids of every broadcast the proxy currently knows about, across all
     * users (unlike fetchBroadcasts(), which is scoped to the logged-in user).
     *
     * @return list<string>|null null when the proxy could not be asked, so callers
     *                           never act on "missing" when the answer is unknown
     */
    public function activeBroadcastIds(): ?array
    {
        if (empty($this->apiBaseUrl)) {
            return null;
        }

        try {
            $response = Http::connectTimeout(2)
                ->timeout(5)
                ->acceptJson()
                ->withHeaders($this->apiToken ? ['X-API-Token' => $this->apiToken] : [])
                ->get($this->apiBaseUrl.'/broadcast');

            if (! $response->successful()) {
                return null;
            }

            return array_values(array_filter(array_column($response->json('broadcasts') ?? [], 'network_id')));
        } catch (Exception $e) {
            Log::warning('Unable to list proxy broadcasts: '.$e->getMessage());

            return null;
        }
    }

    /**
     * Stop a running DVR broadcast on the proxy.
     */
    public function stopDvrBroadcast(string $networkId): bool
    {
        if (empty($this->apiBaseUrl)) {
            Log::warning('DVR stop: M3U Proxy base URL not configured');

            return false;
        }

        try {
            $endpoint = $this->apiBaseUrl.'/broadcast/'.rawurlencode($networkId).'/stop';
            $response = Http::timeout(10)
                ->acceptJson()
                ->withHeaders($this->apiToken ? ['X-API-Token' => $this->apiToken] : [])
                ->post($endpoint);

            if ($response->successful()) {
                Log::debug("DVR broadcast {$networkId} stopped on proxy");

                return true;
            }

            Log::warning("Failed to stop DVR broadcast {$networkId}: ".$response->body());

            return false;
        } catch (Exception $e) {
            Log::error("Error stopping DVR broadcast {$networkId}: ".$e->getMessage());

            return false;
        }
    }

    /**
     * Get the public live HLS URL for an in-progress DVR recording.
     * Clients can connect to this URL to watch the recording in real time.
     */
    public function getDvrBroadcastLiveUrl(string $networkId): string
    {
        return $this->getPublicUrl().'/broadcast/'.rawurlencode($networkId).'/live.m3u8';
    }

    /**
     * Get the API-based live HLS URL for an in-progress DVR recording.
     * Uses the internal API base URL so the editor can reach the proxy from within Docker.
     */
    public function getDvrBroadcastLiveApiUrl(string $networkId): string
    {
        return $this->getApiBaseUrl().'/broadcast/'.rawurlencode($networkId).'/live.m3u8';
    }

    /**
     * Get the API-based segment URL for an in-progress DVR recording.
     * Uses the internal API base URL for editor→proxy requests within Docker.
     */
    public function getDvrBroadcastSegmentApiUrl(string $networkId, string $segment): string
    {
        $baseUrl = $this->getApiBaseUrl();

        if (! str_starts_with($baseUrl, 'http://') && ! str_starts_with($baseUrl, 'https://')) {
            $baseUrl = 'http://'.$baseUrl;
        }

        return $baseUrl.'/broadcast/'.rawurlencode($networkId).'/segment/'.$segment.'.ts';
    }

    /**
     * Get the public segment URL for an in-progress DVR recording.
     */
    public function getDvrBroadcastSegmentUrl(string $networkId, string $segment): string
    {
        return $this->getPublicUrl().'/broadcast/'.rawurlencode($networkId).'/segment/'.$segment.'.ts';
    }

    /**
     * Delete a completed DVR broadcast from the proxy, freeing its HLS segment storage.
     *
     * Called by DvrPostProcessorService after segments have been downloaded and concatenated.
     * Failures are logged and swallowed — the recording is already complete at this point.
     */
    public function cleanupDvrBroadcast(string $networkId): bool
    {
        if (empty($this->apiBaseUrl)) {
            return false;
        }

        try {
            $endpoint = $this->apiBaseUrl.'/broadcast/'.rawurlencode($networkId);
            $response = Http::timeout(10)
                ->acceptJson()
                ->withHeaders($this->apiToken ? ['X-API-Token' => $this->apiToken] : [])
                ->delete($endpoint);

            if ($response->successful()) {
                Log::debug("DVR broadcast {$networkId} cleaned up on proxy");

                return true;
            }

            Log::warning("Failed to cleanup DVR broadcast {$networkId} on proxy: HTTP {$response->status()}");

            return false;
        } catch (Exception $e) {
            Log::warning("DVR: Could not cleanup broadcast {$networkId} on proxy: {$e->getMessage()}");

            return false;
        }
    }
}
