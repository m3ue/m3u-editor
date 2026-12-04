<?php

namespace App\Services;

use App\Http\Controllers\MediaServerProxyController;
use App\Interfaces\MediaServer;
use App\Models\MediaServerIntegration;
use App\Traits\DoesNotSupportLibraryCreation;
use Exception;
use Illuminate\Http\Client\PendingRequest;
use Illuminate\Http\Request;
use Illuminate\Support\Collection;
use Illuminate\Support\Facades\Http;
use Illuminate\Support\Facades\Log;
use RuntimeException;
use Throwable;

class PlexService implements MediaServer
{
    use DoesNotSupportLibraryCreation;

    protected MediaServerIntegration $integration;

    protected string $baseUrl;

    protected string $apiKey;

    public function __construct(MediaServerIntegration $integration)
    {
        $this->integration = $integration;
        $this->baseUrl = $integration->base_url;
        $this->apiKey = $integration->api_key;
    }

    public static function make(MediaServerIntegration $integration): self
    {
        return new self($integration);
    }

    /**
     * The connection and library selection the Rust worker's sync reads Plex with.
     *
     * @return array{base_url: string, headers: list<array{0: string, 1: string}>, request_timeout: int, plex_libraries: array{movies: list<string>, tvshows: list<string>}|null}
     */
    public function rustClientOptions(): array
    {
        return [
            'base_url' => $this->baseUrl,
            'headers' => [['X-Plex-Token', (string) $this->apiKey]],
            'request_timeout' => (int) config('dev.media_server_request_timeout', 30),
            'plex_libraries' => $this->integration->hasLibrarySelection() ? [
                'movies' => array_map('strval', $this->integration->getSelectedLibraryIdsForType('movies')),
                'tvshows' => array_map('strval', $this->integration->getSelectedLibraryIdsForType('tvshows')),
            ] : null,
        ];
    }

    protected function client(): PendingRequest
    {
        return Http::baseUrl($this->baseUrl)
            ->timeout((int) config('dev.media_server_request_timeout', 30))
            ->retry(2, 1000)
            ->withHeaders([
                'X-Plex-Token' => $this->apiKey,
                'Accept' => 'application/json',
            ]);
    }

    /**
     * Cheap reachability probe for stream-start gating. Unlike
     * testConnection() this uses short timeouts and no retries: a dead
     * media server must never stall playback start.
     */
    public function isReachable(): bool
    {
        try {
            return Http::baseUrl($this->baseUrl)
                ->connectTimeout(2)
                ->timeout(3)
                ->withHeaders([
                    'X-Plex-Token' => $this->apiKey,
                    'Accept' => 'application/json',
                ])
                ->get('/identity')
                ->successful();
        } catch (Throwable $e) {
            return false;
        }
    }

    public function testConnection(): array
    {
        try {
            $response = $this->client()->get('/');

            if ($response->successful()) {
                $data = $response->json();
                $serverName = $data['MediaContainer']['friendlyName'] ?? 'Unknown';
                $version = $data['MediaContainer']['version'] ?? 'Unknown';

                return [
                    'success' => true,
                    'message' => 'Connection successful',
                    'server_name' => $serverName,
                    'version' => $version,
                ];
            }

            return [
                'success' => false,
                'message' => 'Server returned status: '.$response->status(),
            ];
        } catch (Exception $e) {
            Log::warning('PlexService: Connection test failed', [
                'integration_id' => $this->integration->id,
                'error' => $e->getMessage(),
            ]);

            return [
                'success' => false,
                'message' => 'Connection failed: '.$e->getMessage(),
            ];
        }
    }

    /**
     * Fetch available libraries from the media server.
     * Returns only movies and TV shows libraries.
     *
     * @return Collection<int, array{id: string, name: string, type: string, item_count: int}>
     */
    public function fetchLibraries(): Collection
    {
        try {
            $response = $this->client()->get('/library/sections');

            if ($response->successful()) {
                $data = $response->json();

                return collect($data['MediaContainer']['Directory'] ?? [])
                    ->filter(function ($library) {
                        // Only include movies and shows libraries
                        $type = $library['type'] ?? '';

                        return in_array($type, ['movie', 'show']);
                    })
                    ->map(function ($library) {
                        $plexType = $library['type'] ?? 'unknown';
                        // Normalize type to match Emby/Jellyfin convention
                        $normalizedType = $plexType === 'movie' ? 'movies' : 'tvshows';

                        return [
                            'id' => $library['key'] ?? '',
                            'name' => $library['title'] ?? 'Unknown Library',
                            'type' => $normalizedType,
                            'item_count' => 0, // Plex doesn't include count in sections endpoint
                            'path' => isset($library['Location'][0]['path'])
                                ? $library['Location'][0]['path']
                                : '',
                        ];
                    })
                    ->values();
            }

            Log::warning('PlexService: Failed to fetch libraries', [
                'integration_id' => $this->integration->id,
                'status' => $response->status(),
            ]);

            return collect();
        } catch (Exception $e) {
            Log::error('PlexService: Error fetching libraries', [
                'integration_id' => $this->integration->id,
                'error' => $e->getMessage(),
            ]);

            return collect();
        }
    }

    public function fetchMovies(): Collection
    {
        $libraries = $this->fetchPlexLibraries('movie');
        $movies = collect();

        foreach ($libraries as $library) {
            try {
                // includeGuids exposes the tmdb/tvdb/imdb ids (ProviderIds)
                // that media-source matching keys on.
                $response = $this->client()->get("/library/sections/{$library['key']}/all", [
                    'includeGuids' => 1,
                ]);

                if ($response->successful()) {
                    $data = $response->json();
                    $items = collect($data['MediaContainer']['Metadata'] ?? [])
                        ->map(fn ($item) => $this->normalizeItem($item));
                    $movies = $movies->concat($items);
                } else {
                    throw new RuntimeException('HTTP '.$response->status());
                }
            } catch (Exception $e) {
                Log::error('PlexService: Error fetching movies from library', [
                    'integration_id' => $this->integration->id,
                    'library_id' => $library['key'],
                    'error' => $e->getMessage(),
                ]);

                // A partial list would make the sync delete everything missing from it.
                throw new RuntimeException("Failed to fetch movies from the media server: {$e->getMessage()}", previous: $e);
            }
        }

        return $movies;
    }

    public function fetchSeries(): Collection
    {
        $libraries = $this->fetchPlexLibraries('show');
        $series = collect();

        foreach ($libraries as $library) {
            try {
                $response = $this->client()->get("/library/sections/{$library['key']}/all", [
                    'includeGuids' => 1,
                ]);

                if ($response->successful()) {
                    $data = $response->json();
                    $items = collect($data['MediaContainer']['Metadata'] ?? [])
                        ->map(fn ($item) => $this->normalizeItem($item));
                    $series = $series->concat($items);
                } else {
                    throw new RuntimeException('HTTP '.$response->status());
                }
            } catch (Exception $e) {
                Log::error('PlexService: Error fetching series from library', [
                    'integration_id' => $this->integration->id,
                    'library_id' => $library['key'],
                    'error' => $e->getMessage(),
                ]);

                // A partial list would make the sync delete everything missing from it.
                throw new RuntimeException("Failed to fetch series from the media server: {$e->getMessage()}", previous: $e);
            }
        }

        return $series;
    }

    /**
     * Fetch all Plex libraries of a specific type.
     * If specific libraries are selected, only returns those libraries.
     *
     * @param  string  $type  'movie' or 'show'
     * @return Collection<int, array>
     */
    protected function fetchPlexLibraries(string $type): Collection
    {
        try {
            $response = $this->client()->get('/library/sections');

            if ($response->successful()) {
                $data = $response->json();
                $libraries = collect($data['MediaContainer']['Directory'] ?? []);

                // Filter by type
                $libraries = $libraries->where('type', $type);

                // Check if specific libraries are selected
                // Map Plex type to normalized type for lookup
                $normalizedType = $type === 'movie' ? 'movies' : 'tvshows';
                $selectedLibraryIds = $this->integration->getSelectedLibraryIdsForType($normalizedType);

                // With a library selection, only selected libraries are imported
                // (none of this type when the user picked none of this type).
                if ($this->integration->hasLibrarySelection()) {
                    $libraries = $libraries->filter(function ($library) use ($selectedLibraryIds) {
                        return in_array($library['key'], $selectedLibraryIds);
                    });
                }

                return $libraries;
            }

            return collect();
        } catch (Exception $e) {
            Log::error('PlexService: Error fetching libraries', [
                'integration_id' => $this->integration->id,
                'error' => $e->getMessage(),
            ]);

            return collect();
        }
    }

    /**
     * Normalize a Plex API item to a common format.
     */
    protected function normalizeItem(array $item): array
    {
        // Extract people by type (actors, directors)
        $people = $item['Role'] ?? [];
        $directors = array_filter($item['Director'] ?? [], fn ($d) => isset($d['tag']));

        // Extract external IDs from Guid array (e.g., "imdb://tt1234567", "tmdb://12345", "tvdb://12345")
        $externalIds = $this->extractExternalIds($item['Guid'] ?? []);

        // Extract bitrate from first media source
        $bitrate = null;
        if (! empty($item['Media'][0]['bitrate'])) {
            $bitrate = (int) $item['Media'][0]['bitrate'];
        }

        // Plex uses different rating fields:
        // - 'rating' is typically the critic score (often empty for TV shows)
        // - 'audienceRating' is the audience/user score (more commonly available)
        // Prefer audienceRating, fall back to rating
        $communityRating = $item['audienceRating'] ?? $item['rating'] ?? null;

        return [
            'Id' => $item['ratingKey'],
            'Name' => $item['title'],
            'OriginalTitle' => $item['originalTitle'] ?? null,
            'Type' => ucfirst($item['type']),
            'ProductionYear' => $item['year'] ?? null,
            'PremiereDate' => $item['originallyAvailableAt'] ?? null,
            // When the item was added to the library (Emby/Jellyfin shape)
            'DateCreated' => ! empty($item['addedAt']) ? gmdate('Y-m-d\TH:i:s\Z', (int) $item['addedAt']) : null,
            'Path' => $item['Media'][0]['Part'][0]['file'] ?? null,
            'CommunityRating' => $communityRating,
            'OfficialRating' => $item['contentRating'] ?? null,
            'Overview' => $item['summary'] ?? null,
            'RunTimeTicks' => isset($item['duration']) ? ($item['duration'] * 10000) : null,
            'IndexNumber' => $item['index'] ?? null,
            'ParentIndexNumber' => $item['parentIndex'] ?? null,
            'Genres' => array_map(fn ($g) => $g['tag'], $item['Genre'] ?? []),
            // Plex has a single studio string (the network for shows); Emby/Jellyfin shape.
            'Studios' => ! empty($item['studio']) ? [['Name' => $item['studio']]] : [],
            'People' => array_map(fn ($p) => [
                'Name' => $p['tag'] ?? $p['name'] ?? null,
                'Type' => 'Actor',
                'Role' => $p['role'] ?? null,
                // Plex exposes only its own agent id (tagKey), never a TMDB
                // person id - left out so downstream cast_list keeps id = null.
                // `thumb` is an absolute URL when present (metadata-static.plex.tv).
                'PrimaryImageUrl' => isset($p['thumb']) && str_starts_with((string) $p['thumb'], 'http')
                    ? $p['thumb']
                    : null,
            ], $people),
            'Directors' => array_map(fn ($d) => $d['tag'], $directors),
            'ImageTags' => [
                'Primary' => $item['thumb'] ?? null,
                'Backdrop' => $item['art'] ?? null,
            ],
            'BackdropImageTags' => ! empty($item['art']) ? [$item['art']] : [],
            'MediaSources' => array_map(fn ($media) => [
                'Container' => $media['container'] ?? null,
                'Bitrate' => $media['bitrate'] ?? null,
            ], $item['Media'] ?? []),
            'Bitrate' => $bitrate,
            'ProviderIds' => $externalIds,
        ];
    }

    /**
     * Extract external IDs (TMDB, TVDB, IMDB) from Plex Guid array.
     */
    protected function extractExternalIds(array $guids): array
    {
        $ids = [
            'Tmdb' => null,
            'Tvdb' => null,
            'Imdb' => null,
        ];

        foreach ($guids as $guid) {
            $id = $guid['id'] ?? null;
            if (! $id) {
                continue;
            }

            if (str_starts_with($id, 'tmdb://')) {
                $ids['Tmdb'] = str_replace('tmdb://', '', $id);
            } elseif (str_starts_with($id, 'tvdb://')) {
                $ids['Tvdb'] = str_replace('tvdb://', '', $id);
            } elseif (str_starts_with($id, 'imdb://')) {
                $ids['Imdb'] = str_replace('imdb://', '', $id);
            }
        }

        return $ids;
    }

    /**
     * Fetch detailed metadata for a single series (includes cast, directors, etc.).
     */
    public function fetchSeriesDetails(string $seriesId): ?array
    {
        try {
            $response = $this->client()->get("/library/metadata/{$seriesId}", [
                'includeGuids' => 1,
            ]);

            if ($response->successful()) {
                $data = $response->json();
                $item = $data['MediaContainer']['Metadata'][0] ?? null;

                return $item ? $this->normalizeItem($item) : null;
            }

            return null;
        } catch (Exception $e) {
            Log::error('PlexService: Error fetching series details', [
                'integration_id' => $this->integration->id,
                'series_id' => $seriesId,
                'error' => $e->getMessage(),
            ]);

            return null;
        }
    }

    public function fetchSeasons(string $seriesId): Collection
    {
        try {
            $response = $this->client()->get("/library/metadata/{$seriesId}/children", [
                'includeGuids' => 1,
            ]);

            if ($response->successful()) {
                $data = $response->json();

                return collect($data['MediaContainer']['Metadata'] ?? [])
                    ->map(fn ($item) => $this->normalizeItem($item));
            }

            throw new RuntimeException('HTTP '.$response->status());
        } catch (Exception $e) {
            Log::error('PlexService: Error fetching seasons', [
                'integration_id' => $this->integration->id,
                'series_id' => $seriesId,
                'error' => $e->getMessage(),
            ]);

            throw new RuntimeException("Failed to fetch seasons from the media server: {$e->getMessage()}", previous: $e);
        }
    }

    public function fetchEpisodes(string $seriesId, ?string $seasonId = null): Collection
    {
        try {
            $endpoint = $seasonId
                ? "/library/metadata/{$seasonId}/children"
                : "/library/metadata/{$seriesId}/allLeaves";

            $response = $this->client()->get($endpoint, [
                'includeGuids' => 1,
            ]);

            if ($response->successful()) {
                $data = $response->json();

                return collect($data['MediaContainer']['Metadata'] ?? [])
                    ->map(fn ($item) => $this->normalizeItem($item));
            }

            throw new RuntimeException('HTTP '.$response->status());
        } catch (Exception $e) {
            Log::error('PlexService: Error fetching episodes', [
                'integration_id' => $this->integration->id,
                'series_id' => $seriesId,
                'season_id' => $seasonId,
                'error' => $e->getMessage(),
            ]);

            throw new RuntimeException("Failed to fetch episodes from the media server: {$e->getMessage()}", previous: $e);
        }
    }

    public function getStreamUrl(string $itemId, string $container = 'ts'): string
    {
        // Use proxy URL to hide API key from external clients
        return MediaServerProxyController::generateStreamProxyUrl(
            $this->integration->id,
            $itemId,
            $container
        );
    }

    /**
     * Resolve a Plex audio or subtitle stream ID from a user preference.
     *
     * @param  array<string, mixed>  $metadata
     */
    protected function resolvePreferredStreamId(array $metadata, int $streamType, string $preference): ?string
    {
        $preference = trim($preference);

        if ($preference === '') {
            return null;
        }

        if (ctype_digit($preference)) {
            return $preference;
        }

        $normalizedPreference = strtolower($preference);
        $streams = $metadata['Media'][0]['Part'][0]['Stream'] ?? [];

        $typed = array_filter($streams, fn ($s) => (int) ($s['streamType'] ?? 0) === $streamType);

        // First pass: exact match on any field
        foreach ($typed as $stream) {
            foreach (['languageCode', 'language', 'title', 'displayTitle', 'extendedDisplayTitle'] as $key) {
                if (strtolower((string) ($stream[$key] ?? '')) === $normalizedPreference) {
                    $id = (string) ($stream['id'] ?? '');

                    return $id !== '' ? $id : null;
                }
            }
        }

        // Second pass: substring match (less precise, used as fallback)
        foreach ($typed as $stream) {
            foreach (['languageCode', 'language', 'title', 'displayTitle', 'extendedDisplayTitle'] as $key) {
                if (str_contains(strtolower((string) ($stream[$key] ?? '')), $normalizedPreference)) {
                    $id = (string) ($stream['id'] ?? '');

                    return $id !== '' ? $id : null;
                }
            }
        }

        return null;
    }

    public function getDirectStreamUrl(Request $request, string $itemId, string $container = 'ts', array $transcodeOptions = []): string
    {
        try {
            $response = $this->client()->get("/library/metadata/{$itemId}");

            if ($response->successful()) {
                $data = $response->json();
                $metadata = $data['MediaContainer']['Metadata'][0] ?? null;

                if ($metadata && isset($metadata['Media'][0]['Part'][0]['key'])) {
                    $partKey = $metadata['Media'][0]['Part'][0]['key'];

                    // Base URL for the stream
                    $streamUrl = "{$this->baseUrl}{$partKey}";

                    // Start with the API key
                    $params = ['X-Plex-Token' => $this->apiKey];

                    // NOTE: Do NOT add 'offset' parameter to direct file URLs.
                    // Plex's direct file endpoint (/library/parts/...) does not support offset.
                    // Seeking for direct files should be handled by FFmpeg's -ss flag or HTTP range requests.
                    // The 'offset' parameter only works with Plex's transcode endpoints.

                    // Forward audio and subtitle stream indexes if provided
                    if ($request->has('AudioStreamIndex')) {
                        $params['audioStreamID'] = $request->input('AudioStreamIndex');
                    }
                    if ($request->has('SubtitleStreamIndex')) {
                        $params['subtitleStreamID'] = $request->input('SubtitleStreamIndex');
                    }

                    if ($request->has('PreferredAudioTrack')) {
                        $audioStreamId = $this->resolvePreferredStreamId(
                            $metadata,
                            2,
                            (string) $request->input('PreferredAudioTrack')
                        );

                        if ($audioStreamId !== null) {
                            $params['audioStreamID'] = $audioStreamId;
                        }
                    }

                    if ($request->has('PreferredSubtitleTrack')) {
                        $subtitleStreamId = $this->resolvePreferredStreamId(
                            $metadata,
                            3,
                            (string) $request->input('PreferredSubtitleTrack')
                        );

                        if ($subtitleStreamId !== null) {
                            $params['subtitleStreamID'] = $subtitleStreamId;
                        }
                    }

                    // If transcode options are provided use Plex's transcode endpoint
                    // UNLESS the caller explicitly requests to skip Plex transcoding via the
                    // 'skip_plex_transcode' flag. This allows direct file access for better
                    // performance when Plex's remuxing creates buffering issues.
                    $skipPlexTranscode = $transcodeOptions['skip_plex_transcode'] ?? false;

                    // Check if there are actual transcode options (excluding internal flags)
                    $hasTranscodeOptions = ! empty(array_diff_key($transcodeOptions, ['skip_plex_transcode' => null, 'session_id' => null]));

                    if ($hasTranscodeOptions && ! $skipPlexTranscode) {
                        $videoBitrate = $transcodeOptions['video_bitrate'] ?? null;
                        $audioBitrate = $transcodeOptions['audio_bitrate'] ?? null;
                        $maxWidth = $transcodeOptions['max_width'] ?? null;
                        $maxHeight = $transcodeOptions['max_height'] ?? null;
                        $resolution = $maxWidth && $maxHeight
                            ? "{$maxWidth}x{$maxHeight}"
                            : null;

                        $transcodeParams = array_filter([
                            'url' => $streamUrl,
                            'X-Plex-Token' => $this->apiKey,
                            'videoBitrate' => $videoBitrate,
                            'audioBitrate' => $audioBitrate,
                            'videoResolution' => $resolution,
                            'audioStreamID' => $params['audioStreamID'] ?? null,
                            'subtitleStreamID' => $params['subtitleStreamID'] ?? null,
                        ]);

                        // Preferred flow: ask Plex's universal decision endpoint for the correct
                        // start URL (it will provide session, protocol, and other required params).
                        //
                        // IMPORTANT: The session ID must be generated BEFORE calling the decision
                        // endpoint and included in its query parameters. Plex uses this call to
                        // "prime" the transcode session on the server. If start.m3u8 is called
                        // without a prior decision call using the same session, Plex returns 400.
                        try {
                            // Reuse a previously generated session ID when retrying, to avoid
                            // accumulating orphaned phantom sessions on Plex. Each call to
                            // /decision with a NEW session ID primes a new server-side transcode
                            // context that cannot be stopped via the stop endpoint if it was never
                            // fully consumed. By reusing the same session ID, subsequent /decision
                            // calls simply re-prime the existing context instead of creating new ones.
                            $sessionId = $transcodeOptions['session_id'] ?? bin2hex(random_bytes(8));
                            $decisionEndpoint = $this->baseUrl.'/video/:/transcode/universal/decision';
                            $decisionParams = [
                                'path' => "/library/metadata/{$itemId}",
                                'mediaIndex' => 0,
                                'partIndex' => 0,
                                'protocol' => 'hls',
                                'directPlay' => 0,
                                'directStream' => 1,
                                'fastSeek' => 1,
                                'location' => 'lan',
                                'hasMDE' => 1,
                                'session' => $sessionId,
                                'X-Plex-Client-Identifier' => 'm3u-proxy',
                            ];

                            // Merge transcode params (bitrate, resolution) so the
                            // decision endpoint actually applies the requested scaling.
                            $decisionParams = array_merge($decisionParams, $transcodeParams);

                            // Include seek position if provided via StartTimeTicks
                            if ($request->has('StartTimeTicks')) {
                                $ticks = (int) $request->input('StartTimeTicks');
                                $offsetSeconds = $this->ticksToSeconds($ticks);
                                if ($offsetSeconds !== null && $offsetSeconds > 0) {
                                    // Plex uses 'offset' in seconds for transcode seeking
                                    $decisionParams['offset'] = $offsetSeconds;
                                }
                            }

                            Log::debug('Calling Plex decision endpoint', [
                                'endpoint' => $decisionEndpoint,
                                'params' => $decisionParams,
                                'headers' => ['X-Plex-Product' => 'm3u-proxy', 'X-Plex-Client-Identifier' => 'm3u-proxy'],
                            ]);

                            $decisionResp = Http::timeout(15)
                                ->withHeaders([
                                    'X-Plex-Token' => $this->apiKey,
                                    'X-Plex-Product' => 'Plex Web',
                                    'X-Plex-Client-Identifier' => 'm3u-proxy',
                                    'X-Plex-Platform' => 'Chrome',
                                    'X-Plex-Device' => 'OSX',
                                    'Accept-Language' => 'en',
                                ])
                                ->withoutRedirecting()
                                ->get($decisionEndpoint, $decisionParams);

                            // Expect a redirect (Location header) pointing to the actual start.* URL
                            if (in_array($decisionResp->status(), [301, 302, 303, 307, 308], true)) {
                                $loc = $decisionResp->header('Location');
                                if ($loc) {
                                    // Make absolute if necessary
                                    if (str_starts_with($loc, '/')) {
                                        $startUrl = rtrim($this->baseUrl, '/').$loc;
                                    } else {
                                        $startUrl = $loc;
                                    }

                                    Log::info('Plex decision returned start URL', [
                                        'item_id' => $itemId,
                                        'start_url' => $startUrl,
                                    ]);

                                    return $startUrl;
                                }
                            }

                            // If decision returned XML/200 but no redirect, construct start URL directly.
                            // The decision call above (with session=$sessionId) has already "primed"
                            // the transcode session on Plex. We MUST reuse the same session ID here.
                            // IMPORTANT: Do NOT make GET requests to start endpoints - that consumes the
                            // Plex session and causes HTTP 400 when FFmpeg tries to access the URL later.
                            if ($decisionResp->successful() && ! empty($decisionResp->body())) {
                                // Build start URL directly - prefer HLS (start.m3u8) as it's more compatible with FFmpeg
                                $startEndpoint = $this->baseUrl.'/video/:/transcode/universal/start.m3u8';

                                $endpointParams = array_merge($decisionParams, [
                                    'X-Plex-Token' => $this->apiKey,
                                    'X-Plex-Client-Profile-Extra' => 'append-transcode-target-codec(type=videoProfile&context=streaming&videoCodec=h264&audioCodec=aac&protocol=hls)',
                                ]);

                                $query = http_build_query($endpointParams);
                                $startUrl = $startEndpoint.'?'.$query;

                                Log::info('Plex transcode URL constructed (without pre-fetch)', [
                                    'item_id' => $itemId,
                                    'session_id' => $sessionId,
                                    'start_url' => $startUrl,
                                ]);

                                return $startUrl;
                            }

                            // Decision endpoint failed or returned empty
                            Log::warning('Plex decision endpoint did not return usable response', [
                                'endpoint' => $decisionEndpoint,
                                'status' => $decisionResp->status(),
                                'body_snippet' => substr($decisionResp->body(), 0, 500),
                            ]);

                            return '';
                        } catch (Exception $e) {
                            Log::error('Error calling Plex decision endpoint', [
                                'exception' => $e->getMessage(),
                                'item_id' => $itemId,
                            ]);

                            return '';
                        }
                    }

                    // Return the full URL with query parameters for direct streaming
                    return $streamUrl.'?'.http_build_query($params);
                }
            }

            Log::warning('PlexService: Could not retrieve part key for streaming', [
                'integration_id' => $this->integration->id,
                'item_id' => $itemId,
            ]);

            return '';
        } catch (Exception $e) {
            Log::error('PlexService: Error getting direct stream URL', [
                'integration_id' => $this->integration->id,
                'item_id' => $itemId,
                'error' => $e->getMessage(),
            ]);

            return '';
        }
    }

    /**
     * Stop an active Plex transcode session.
     *
     * This should be called when a broadcast is stopped to free up the
     * transcode slot on the Plex server. Without this, the old session
     * lingers and can cause 400 Bad Request errors when starting a new
     * transcode session for the same content.
     */
    public function stopTranscodeSession(string $sessionId): bool
    {
        try {
            $response = Http::timeout(10)
                ->withHeaders([
                    'X-Plex-Token' => $this->apiKey,
                    'X-Plex-Client-Identifier' => 'm3u-proxy',
                ])
                ->get("{$this->baseUrl}/video/:/transcode/universal/stop", [
                    'session' => $sessionId,
                ]);

            if ($response->successful()) {
                Log::info('Plex transcode session stopped', [
                    'session_id' => $sessionId,
                ]);

                return true;
            }

            Log::warning('Failed to stop Plex transcode session', [
                'session_id' => $sessionId,
                'status' => $response->status(),
            ]);

            return false;
        } catch (Exception $e) {
            Log::warning('Error stopping Plex transcode session (may already be stopped)', [
                'session_id' => $sessionId,
                'exception' => $e->getMessage(),
            ]);

            return false;
        }
    }

    /**
     * Wait until a specific transcode session is no longer active on the Plex server.
     *
     * After calling stopTranscodeSession(), Plex may take a few seconds to fully
     * release the session. This method polls the /transcode/sessions endpoint
     * to verify the session is gone before proceeding.
     *
     * @param  string  $sessionId  The transcode session ID to wait for
     * @param  int  $maxAttempts  Maximum number of poll attempts
     * @param  int  $intervalSeconds  Seconds between polls
     * @return bool True if session was confirmed released, false if timed out
     */
    public function waitForTranscodeSessionRelease(string $sessionId, int $maxAttempts = 6, int $intervalSeconds = 2): bool
    {
        for ($attempt = 1; $attempt <= $maxAttempts; $attempt++) {
            try {
                $response = Http::timeout(5)
                    ->withHeaders([
                        'X-Plex-Token' => $this->apiKey,
                        'Accept' => 'application/json',
                    ])
                    ->get("{$this->baseUrl}/transcode/sessions");

                if ($response->successful()) {
                    $sessions = $response->json('MediaContainer.Metadata', []);

                    // Check if our session ID still appears in the active transcodes
                    $stillActive = collect($sessions)->contains(function ($session) use ($sessionId) {
                        return ($session['Session']['id'] ?? null) === $sessionId
                            || ($session['key'] ?? null) === $sessionId;
                    });

                    if (! $stillActive) {
                        Log::info('Plex transcode session confirmed released', [
                            'session_id' => $sessionId,
                            'attempt' => $attempt,
                        ]);

                        return true;
                    }

                    Log::debug('Plex transcode session still active, waiting...', [
                        'session_id' => $sessionId,
                        'attempt' => $attempt,
                        'active_sessions' => count($sessions),
                    ]);
                }
            } catch (Exception $e) {
                Log::debug('Error polling Plex transcode sessions', [
                    'session_id' => $sessionId,
                    'attempt' => $attempt,
                    'exception' => $e->getMessage(),
                ]);
            }

            if ($attempt < $maxAttempts) {
                sleep($intervalSeconds);
            }
        }

        Log::warning('Timed out waiting for Plex transcode session release', [
            'session_id' => $sessionId,
            'max_attempts' => $maxAttempts,
        ]);

        return false;
    }

    public function getImageUrl(string $itemId, string $imageType = 'Primary'): string
    {
        // Use proxy URL to hide API key from external clients
        return MediaServerProxyController::generateImageProxyUrl(
            $this->integration->id,
            $itemId,
            $imageType
        );
    }

    public function getDirectImageUrl(string $itemId, string $imageType = 'Primary', ?int $maxWidth = null): string
    {
        $thumb = $imageType === 'Primary' ? 'thumb' : 'art';
        $path = "/library/metadata/{$itemId}/{$thumb}";

        if (! $maxWidth) {
            return "{$this->baseUrl}{$path}?X-Plex-Token={$this->apiKey}";
        }

        // Plex's photo transcoder fits the image inside width x height; a tall
        // box makes the width the only real limit.
        return "{$this->baseUrl}/photo/:/transcode?".http_build_query([
            'width' => $maxWidth,
            'height' => $maxWidth * 4,
            'upscale' => 0,
            'url' => $path,
            'X-Plex-Token' => $this->apiKey,
        ]);
    }

    public function extractGenres(array $item): array
    {
        $genres = $item['Genres'] ?? [];

        if (empty($genres)) {
            return ['Uncategorized'];
        }

        if ($this->integration->genre_handling === 'primary') {
            return [reset($genres)];
        }

        return $genres;
    }

    public function getContainerExtension(array $item): string
    {
        $mediaSources = $item['MediaSources'] ?? [];

        if (! empty($mediaSources)) {
            $container = $mediaSources[0]['Container'] ?? null;
            if ($container) {
                return strtolower($container);
            }
        }

        // Default fallback
        return 'ts';
    }

    public function ticksToSeconds(?int $ticks): ?int
    {
        if ($ticks === null) {
            return null;
        }

        // 10,000,000 ticks = 1 second
        return (int) ($ticks / 10000000);
    }

    /**
     * Trigger a library refresh/scan on the Plex server.
     * Refreshes all movie and TV show libraries.
     *
     * @return array{success: bool, message: string}
     */
    public function refreshLibrary(): array
    {
        try {
            // Get all libraries first
            $response = $this->client()->get('/library/sections');

            if (! $response->successful()) {
                return [
                    'success' => false,
                    'message' => 'Failed to fetch library sections: '.$response->status(),
                ];
            }

            $data = $response->json();
            $sections = $data['MediaContainer']['Directory'] ?? [];

            // Filter to only movie and show libraries
            $librariesToRefresh = collect($sections)->filter(function ($library) {
                $type = $library['type'] ?? '';

                return in_array($type, ['movie', 'show']);
            });

            if ($librariesToRefresh->isEmpty()) {
                return [
                    'success' => true,
                    'message' => 'No movie or TV libraries found to refresh',
                ];
            }

            $refreshedCount = 0;
            $errors = [];

            foreach ($librariesToRefresh as $library) {
                $sectionKey = $library['key'] ?? null;
                if (! $sectionKey) {
                    continue;
                }

                $refreshResponse = $this->client()->get("/library/sections/{$sectionKey}/refresh");

                if ($refreshResponse->successful()) {
                    $refreshedCount++;
                    Log::info('PlexService: Library section refresh triggered', [
                        'integration_id' => $this->integration->id,
                        'section_key' => $sectionKey,
                        'section_name' => $library['title'] ?? 'Unknown',
                    ]);
                } else {
                    $errors[] = $library['title'] ?? $sectionKey;
                    Log::warning('PlexService: Failed to refresh library section', [
                        'integration_id' => $this->integration->id,
                        'section_key' => $sectionKey,
                        'status' => $refreshResponse->status(),
                    ]);
                }
            }

            if ($refreshedCount > 0) {
                $message = "Library refresh triggered for {$refreshedCount} section(s)";
                if (! empty($errors)) {
                    $message .= '. Failed: '.implode(', ', $errors);
                }

                return [
                    'success' => true,
                    'message' => $message,
                ];
            }

            return [
                'success' => false,
                'message' => 'Failed to refresh any libraries: '.implode(', ', $errors),
            ];
        } catch (Exception $e) {
            Log::error('PlexService: Error triggering library refresh', [
                'integration_id' => $this->integration->id,
                'error' => $e->getMessage(),
            ]);

            return [
                'success' => false,
                'message' => 'Failed to trigger refresh: '.$e->getMessage(),
            ];
        }
    }

    public function getSubtitleUrl(string $itemId, int $seekSeconds = 0, ?string $preferredLanguage = null): ?array
    {
        return null;
    }

    /**
     * @return array{
     *     audio: list<array{index: int, label: string, language: ?string}>,
     *     subtitle: list<array{index: int, label: string, language: ?string}>,
     * }
     */
    public function getAvailableTracks(string $itemId): array
    {
        $empty = ['audio' => [], 'subtitle' => []];

        try {
            $response = $this->client()->get("/library/metadata/{$itemId}");

            if (! $response->successful()) {
                return $empty;
            }

            $metadata = $response->json('MediaContainer.Metadata.0');
            $streams = $metadata['Media'][0]['Part'][0]['Stream'] ?? [];

            $tracks = ['audio' => [], 'subtitle' => []];
            $typeMap = [2 => 'audio', 3 => 'subtitle'];
            // Tracks the type-relative position FFmpeg itself would assign via
            // `0:a:N`/`0:s:N` — incremented for every embedded stream of that type,
            // including ones we don't offer as a pick (e.g. a bitmap subtitle). FFmpeg
            // addresses raw container stream slots regardless of codec, so a bitmap
            // stream sitting between two text subtitle streams still occupies a slot;
            // excluding it from this counter (as an earlier version did) desynced every
            // later text stream's stored position from what FFmpeg actually sees,
            // silently selecting the wrong subtitle track.
            $positionByType = ['audio' => 0, 'subtitle' => 0];

            foreach ($streams as $stream) {
                $type = $typeMap[(int) ($stream['streamType'] ?? 0)] ?? null;
                if (! $type) {
                    continue;
                }

                $language = $stream['language'] ?? $stream['languageCode'] ?? null;
                $label = $stream['extendedDisplayTitle'] ?? $stream['displayTitle'] ?? $stream['title'] ?? ($language ?? 'Unknown');

                // External streams (a sidecar subtitle file sitting next to the video,
                // not muxed into it — Plex labels these "(... External)" in its own
                // extendedDisplayTitle, confirmed against a real server) can never be
                // reached via FFmpeg's `-map 0:s:{N}?` type-relative addressing when
                // opening the raw file directly — that only sees streams actually
                // embedded in the container, so these never occupy one of its position
                // slots either. Plex flags this with a 'key' attribute pointing at the
                // external file; fall back to the label text since that's the only
                // signal confirmed against real Plex API output.
                if (! empty($stream['key']) || str_contains(strtolower($label), 'external')) {
                    continue;
                }

                // Position among embedded streams of this same type seen so far
                // (0-indexed) — matches FFmpeg's own `0:a:N`/`0:s:N` type-relative
                // addressing when opening this file directly. Plex's 'id' is a
                // database-wide stream identifier with no relationship to FFmpeg's
                // numbering, so it's only usable server-side (Server mode's
                // PreferredAudioTrack resolution).
                $position = $positionByType[$type]++;

                // Bitmap subtitle formats (PGS/VobSub/DVD — common on Blu-ray rips) can't
                // be converted to WebVTT, FFmpeg's default HLS subtitle codec (text-to-text
                // or bitmap-to-bitmap only). Mapping one for Direct/Local's embedded
                // subtitle output crashes FFmpeg outright ("Subtitle encoding currently
                // only possible from text to text or bitmap to bitmap") rather than
                // degrading gracefully — confirmed against a real broadcast. Plex has no
                // Emby-style IsTextSubtitleStream flag, so this allowlists known text
                // codec names instead of trying to denylist every bitmap format. Excluded
                // from the offered list (after claiming its position slot above), not
                // from the counting itself.
                if ($type === 'subtitle' && ! in_array(strtolower((string) ($stream['codec'] ?? '')), ['srt', 'subrip', 'ass', 'ssa', 'webvtt', 'text'], true)) {
                    continue;
                }

                $tracks[$type][] = [
                    'index' => "{$position}:".((int) ($stream['id'] ?? 0)),
                    'label' => $label,
                    'language' => $language,
                ];
            }

            return $tracks;
        } catch (Exception $e) {
            Log::warning('PlexService: Failed to list available tracks', [
                'item_id' => $itemId,
                'error' => $e->getMessage(),
            ]);

            return $empty;
        }
    }

    public function getStreamByteSize(string $itemId): ?array
    {
        return null;
    }
}
