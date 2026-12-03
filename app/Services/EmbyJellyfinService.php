<?php

namespace App\Services;

use App\Http\Controllers\MediaServerProxyController;
use App\Interfaces\MediaServer;
use App\Models\MediaServerIntegration;
use Exception;
use Illuminate\Http\Client\PendingRequest;
use Illuminate\Http\Request;
use Illuminate\Support\Collection;
use Illuminate\Support\Facades\Http;
use Illuminate\Support\Facades\Log;
use RuntimeException;
use Throwable;

/**
 * EmbyJellyfinService - The "Brain" for Emby/Jellyfin integration
 *
 * Handles all communication with Emby/Jellyfin media servers.
 * Both platforms share the same API structure and authentication.
 */
class EmbyJellyfinService implements MediaServer
{
    /**
     * Items fetched per /Items request when listing a library. Paging keeps
     * each response small enough for slow or remote servers to answer within
     * the request timeout, instead of returning a whole library at once.
     */
    protected const LIBRARY_PAGE_SIZE = 200;

    protected MediaServerIntegration $integration;

    protected string $baseUrl;

    protected string $apiKey;

    /**
     * Cache of stream byte-size lookups, keyed by itemId:baseUrl. Static because
     * the same item may be looked up repeatedly across the lifetime of a long-running
     * broadcast worker tick — a per-instance cache would re-fetch on every new
     * MediaServerService::make() call.
     *
     * @var array<string, array{bytes: int, runtime_ticks: int|null, runtime_seconds: float|null}>
     */
    protected static array $streamByteSizeCache = [];

    /**
     * Create a new EmbyJellyfinService instance.
     */
    public function __construct(MediaServerIntegration $integration)
    {
        $this->integration = $integration;
        $this->baseUrl = $integration->base_url;
        $this->apiKey = $integration->api_key;
    }

    /**
     * Static factory method for convenience.
     */
    public static function make(MediaServerIntegration $integration): self
    {
        return new self($integration);
    }

    /**
     * Headers that authenticate JSON API requests against the media server.
     *
     * Jellyfin 12 removed the legacy X-Emby-Token header, so Jellyfin uses the
     * Authorization header with the MediaBrowser scheme (also accepted by
     * Jellyfin 10.8+). Emby keeps the header it has always documented. The two
     * mechanisms must never be combined on one request, since Jellyfin 12 rejects
     * requests carrying more than one token.
     *
     * @return array<string, string>
     */
    protected function authHeaders(): array
    {
        if ($this->integration->isJellyfin()) {
            return [
                'Authorization' => sprintf(
                    'MediaBrowser Token="%s", Client="m3u editor", Device="m3u editor", DeviceId="%s", Version="%s"',
                    $this->apiKey,
                    $this->deviceId(),
                    (string) config('dev.version', '1.0.0'),
                ),
            ];
        }

        return ['X-Emby-Token' => $this->apiKey];
    }

    /**
     * DeviceId reported to the server. User-login integrations reuse the
     * DeviceId their session token was issued for, so the server keeps
     * showing one device for this integration.
     */
    protected function deviceId(): string
    {
        if ($this->integration->usesUserLogin() && filled($this->integration->server_username)) {
            return self::userLoginDeviceId($this->baseUrl, $this->integration->server_username);
        }

        return substr(sha1('m3u-editor:'.($this->integration->id ?? '')), 0, 32);
    }

    /**
     * Stable DeviceId for a username/password login. Emby and Jellyfin
     * revoke a user's earlier session for the same DeviceId on each new
     * login, so re-entering the password replaces the old token instead of
     * piling up devices on the server. It is derived from the server URL and
     * username (not the record id) because the first login runs before the
     * integration is saved.
     */
    public static function userLoginDeviceId(string $baseUrl, string $username): string
    {
        return substr(sha1('m3u-editor:user:'.config('app.key').'|'.rtrim($baseUrl, '/').'|'.mb_strtolower($username)), 0, 32);
    }

    /**
     * Exchange a server user's username and password for a session token
     * via /Users/AuthenticateByName. Works for non-admin users, which cannot
     * create API keys. The password is only sent to the media server and is
     * never stored.
     *
     * @return array{success: bool, message: string, access_token?: string, user_id?: string, user_name?: string, is_admin?: bool}
     */
    public static function authenticateByName(MediaServerIntegration $integration, string $username, string $password): array
    {
        $baseUrl = $integration->base_url;
        $authorization = sprintf(
            'MediaBrowser Client="m3u editor", Device="m3u editor", DeviceId="%s", Version="%s"',
            self::userLoginDeviceId($baseUrl, $username),
            (string) config('dev.version', '1.0.0'),
        );

        try {
            $response = Http::baseUrl($baseUrl)
                ->timeout(30)
                ->withoutRedirecting()
                ->withHeaders([
                    // Jellyfin 12 only reads the standard Authorization header;
                    // Emby reads X-Emby-Authorization.
                    $integration->isJellyfin() ? 'Authorization' : 'X-Emby-Authorization' => $authorization,
                    'Accept' => 'application/json',
                ])
                ->post('/Users/AuthenticateByName', [
                    'Username' => $username,
                    'Pw' => $password,
                ]);

            if (in_array($response->status(), [401, 403], true)) {
                return [
                    'success' => false,
                    'message' => __('Invalid username or password.'),
                ];
            }

            $accessToken = $response->json('AccessToken');
            $userId = $response->json('User.Id');

            if (! $response->successful() || ! is_string($accessToken) || $accessToken === '' || ! is_string($userId) || $userId === '') {
                return [
                    'success' => false,
                    'message' => __('Login failed. Server returned status: :status', ['status' => $response->status()]),
                ];
            }

            return [
                'success' => true,
                'message' => __('Signed in successfully'),
                'access_token' => $accessToken,
                'user_id' => $userId,
                'user_name' => (string) ($response->json('User.Name') ?? $username),
                'is_admin' => (bool) $response->json('User.Policy.IsAdministrator', false),
            ];
        } catch (Throwable $e) {
            Log::warning('EmbyJellyfinService: User login failed', [
                'integration_id' => $integration->id,
                'error' => $e->getMessage(),
            ]);

            return [
                'success' => false,
                'message' => __('Login failed: :error', ['error' => $e->getMessage()]),
            ];
        }
    }

    /**
     * Add the UserId parameter to an item query for user-login
     * integrations, so results honor that user's library access. API-key
     * integrations keep their existing unscoped queries.
     *
     * @param  array<string, mixed>  $params
     * @return array<string, mixed>
     */
    protected function userScopedParams(array $params): array
    {
        if ($this->integration->usesUserLogin() && filled($this->integration->server_user_id)) {
            $params['UserId'] = $this->integration->server_user_id;
        }

        return $params;
    }

    /**
     * Query-parameter name that authenticates raw media URLs fetched by
     * external players and proxies, which cannot attach request headers.
     * Jellyfin 12 removed the legacy lowercase api_key parameter; ApiKey is
     * the supported form (accepted by Jellyfin 10.8+). Emby keeps api_key.
     */
    protected function authQueryParamName(): string
    {
        return $this->integration->isJellyfin() ? 'ApiKey' : 'api_key';
    }

    /**
     * How the Rust worker reaches the server for a sync (`media-server.sync`): the same base
     * URL, auth headers, timeout and user scoping client() and userScopedParams() use.
     *
     * @return array{base_url: string, headers: list<array{0: string, 1: string}>, request_timeout: int, scoped_user_id: ?string, server_user_id: ?string}
     */
    public function rustClientOptions(): array
    {
        return [
            'base_url' => $this->baseUrl,
            'headers' => array_map(fn (string $name, string $value): array => [$name, $value], array_keys($this->authHeaders()), $this->authHeaders()),
            'request_timeout' => (int) config('dev.media_server_request_timeout', 30),
            'scoped_user_id' => $this->userScopedParams([])['UserId'] ?? null,
            'server_user_id' => ! empty($this->integration->server_user_id) ? $this->integration->server_user_id : null,
        ];
    }

    /**
     * Get a configured HTTP client for the media server.
     */
    protected function client(bool $withoutRedirecting = false): PendingRequest
    {
        $client = Http::baseUrl($this->baseUrl)
            ->timeout((int) config('dev.media_server_request_timeout', 30))
            ->withHeaders(array_merge($this->authHeaders(), [
                'Accept' => 'application/json',
            ]));

        return $withoutRedirecting
            ? $client->withoutRedirecting()
            : $client->retry(2, 1000);
    }

    /**
     * Cheap reachability probe for stream-start gating. Unlike
     * testConnection() this uses short timeouts and no retries (the
     * non-redirecting client skips them): a dead media server must never
     * stall playback start for ~90s.
     */
    public function isReachable(): bool
    {
        try {
            return $this->client(withoutRedirecting: true)
                ->connectTimeout(2)
                ->timeout(3)
                ->get('/System/Info/Public')
                ->successful();
        } catch (Throwable $e) {
            return false;
        }
    }

    /**
     * Test connection to the media server.
     *
     * @return array{success: bool, message: string, server_name?: string, version?: string}
     */
    public function testConnection(): array
    {
        try {
            $response = $this->client()->get('/System/Info/Public');

            if ($response->successful()) {
                $data = $response->json();

                return [
                    'success' => true,
                    'message' => 'Connection successful',
                    'server_name' => $data['ServerName'] ?? 'Unknown',
                    'version' => $data['Version'] ?? 'Unknown',
                ];
            }

            return [
                'success' => false,
                'message' => 'Server returned status: '.$response->status(),
            ];
        } catch (Exception $e) {
            Log::warning('MediaServerService: Connection test failed', [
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
     * Returns movies, TV shows, and Mixed Content libraries. Emby reports a Mixed
     * Content library with an empty/missing CollectionType, so it's normalized to 'mixed'.
     *
     * @return Collection<int, array{id: string, name: string, type: string, item_count: int}>
     */
    public function fetchLibraries(bool $withoutRedirecting = false, bool $failClosed = false): Collection
    {
        if ($this->integration->usesUserLogin()) {
            return $this->fetchUserLibraries($withoutRedirecting, $failClosed);
        }

        try {
            $response = $this->client($withoutRedirecting)->get('/Library/VirtualFolders');

            if ($response->successful()) {
                $data = $response->json();

                return collect($data ?? [])
                    ->map(function ($library) {
                        $collectionType = $library['CollectionType'] ?? null;
                        $locations = is_array($library['Locations'] ?? null)
                            ? array_values($library['Locations'])
                            : array_values(array_filter([$library['Path'] ?? null]));

                        return [
                            'id' => $library['ItemId'] ?? $library['Id'] ?? '',
                            'name' => $library['Name'] ?? 'Unknown Library',
                            'type' => in_array($collectionType, ['movies', 'tvshows'], true)
                                ? $collectionType
                                : 'mixed',
                            'item_count' => $library['ChildCount'] ?? 0,
                            'paths' => $locations,
                            'path' => implode(', ', $locations),
                        ];
                    })
                    ->values();
            }

            Log::warning('EmbyJellyfinService: Failed to fetch libraries', [
                'integration_id' => $this->integration->id,
                'status' => $response->status(),
            ]);

            if ($failClosed) {
                throw new RuntimeException('Emby library inventory request failed.');
            }

            return collect();
        } catch (Exception $e) {
            Log::error('EmbyJellyfinService: Error fetching libraries', [
                'integration_id' => $this->integration->id,
                'error' => $e->getMessage(),
            ]);

            if ($failClosed) {
                throw $e;
            }

            return collect();
        }
    }

    /**
     * Fetch the libraries visible to a user-login integration. Non-admin
     * users cannot read /Library/VirtualFolders, so this uses the user's
     * views, whose ids match the library ids admin keys see. Views that are
     * not libraries (playlists, collections, Live TV, channels) are left out,
     * and folder paths are not exposed to regular users.
     *
     * @return Collection<int, array{id: string, name: string, type: string, item_count: int, paths: list<string>, path: string}>
     */
    protected function fetchUserLibraries(bool $withoutRedirecting, bool $failClosed): Collection
    {
        try {
            $response = $this->client($withoutRedirecting)->get("/Users/{$this->getUserId()}/Views");

            if ($response->successful()) {
                return collect($response->json('Items') ?? [])
                    ->reject(fn (array $view): bool => in_array($view['CollectionType'] ?? null, ['playlists', 'boxsets', 'livetv', 'channels'], true))
                    ->map(function (array $view): array {
                        $collectionType = $view['CollectionType'] ?? null;

                        return [
                            'id' => $view['Id'] ?? '',
                            'name' => $view['Name'] ?? 'Unknown Library',
                            'type' => in_array($collectionType, ['movies', 'tvshows'], true)
                                ? $collectionType
                                : 'mixed',
                            'item_count' => $view['ChildCount'] ?? 0,
                            'paths' => [],
                            'path' => '',
                        ];
                    })
                    ->values();
            }

            Log::warning('EmbyJellyfinService: Failed to fetch user libraries', [
                'integration_id' => $this->integration->id,
                'status' => $response->status(),
            ]);

            if ($failClosed) {
                throw new RuntimeException('Emby library inventory request failed.');
            }

            return collect();
        } catch (Exception $e) {
            Log::error('EmbyJellyfinService: Error fetching user libraries', [
                'integration_id' => $this->integration->id,
                'error' => $e->getMessage(),
            ]);

            if ($failClosed) {
                throw $e;
            }

            return collect();
        }
    }

    /**
     * @param  list<string>  $paths
     * @return array{success: bool, created: bool, message: string, library: array<string, mixed>|null, drift: bool}
     */
    public function createLibrary(
        string $name,
        string $collectionType,
        array $paths,
        bool $refreshLibrary = true,
        ?string $libraryId = null,
        bool $createIfMissing = true,
    ): array {
        if (! $this->integration->isEmby()) {
            return $this->libraryResult(false, false, 'Managed library creation is supported only for Emby.');
        }

        if (! in_array($collectionType, ['movies', 'tvshows'], true)) {
            return $this->libraryResult(false, false, 'Invalid Emby library collection type.');
        }

        $paths = array_values(array_unique(array_map(
            fn (mixed $path): string => is_string($path) ? trim($path) : '',
            $paths,
        )));
        $validPaths = array_filter($paths, MediaServerIntegration::isSafeWritablePath(...));

        if ($paths === [] || count($validPaths) !== count($paths)) {
            if ($libraryId !== null) {
                return $this->libraryResult(true, false, 'Existing Emby library mapping path is unsafe.', drift: true);
            }

            return $this->libraryResult(false, false, 'Invalid Emby library path.');
        }

        $writableRoots = $this->integration->getEmbyPublisherWritablePaths();
        $hasUnwritablePath = false;
        foreach ($paths as $path) {
            if (! MediaServerIntegration::isPathWithinAnyWritableRoot($path, $writableRoots)) {
                $hasUnwritablePath = true;

                break;
            }
        }
        if ($hasUnwritablePath) {
            if ($libraryId !== null) {
                return $this->libraryResult(true, false, 'Existing Emby library mapping path is no longer writable.', drift: true);
            }

            return $this->libraryResult(false, false, 'Emby library path is not companion-writable.');
        }

        $containsRequestedPaths = function (array $library) use ($paths): bool {
            foreach ($paths as $path) {
                $containsPath = false;
                foreach ($library['paths'] ?? [] as $libraryPath) {
                    if (is_string($libraryPath)
                        && MediaServerIntegration::isPathWithinWritableRoot($path, $libraryPath)) {
                        $containsPath = true;

                        break;
                    }
                }

                if (! $containsPath) {
                    return false;
                }
            }

            return true;
        };

        $matchesRequest = fn (array $library): bool => $library['name'] === $name
            && $library['type'] === $collectionType
            && $containsRequestedPaths($library);

        $createAttempted = false;

        try {
            $existingLibraries = $this->fetchLibraries(withoutRedirecting: true, failClosed: true);
            $existingLibrary = $libraryId === null
                ? null
                : $existingLibraries->firstWhere('id', $libraryId);

            if ($existingLibrary !== null) {
                $drift = ! $matchesRequest($existingLibrary);

                return $this->libraryResult(true, false, 'Existing Emby library found by ID.', $existingLibrary, $drift);
            }

            if ($libraryId !== null) {
                return $this->libraryResult(true, false, 'Existing Emby library ID was not found.', drift: true);
            }

            $existingLibrary = $existingLibraries->first($matchesRequest);

            if ($existingLibrary !== null) {
                return $this->libraryResult(true, false, 'Existing managed Emby library found.', $existingLibrary);
            }

            $conflictingLibrary = $existingLibraries->firstWhere('name', $name);

            if ($conflictingLibrary !== null) {
                return $this->libraryResult(false, false, 'An Emby library with this name has different settings.', $conflictingLibrary, true);
            }

            $conflictingPathLibrary = $existingLibraries->first(function (array $library) use ($paths): bool {
                foreach ($library['paths'] ?? [] as $libraryPath) {
                    foreach ($paths as $path) {
                        if (is_string($libraryPath)
                            && (MediaServerIntegration::isPathWithinWritableRoot($path, $libraryPath)
                                || MediaServerIntegration::isPathWithinWritableRoot($libraryPath, $path))) {
                            return true;
                        }
                    }
                }

                return false;
            });

            if ($conflictingPathLibrary !== null) {
                return $this->libraryResult(false, false, 'An Emby library already uses this managed path.', $conflictingPathLibrary, true);
            }

            if (! $createIfMissing) {
                return $this->libraryResult(true, false, 'Managed Emby library is pending inventory.');
            }

            $payload = [
                'Name' => $name,
                'CollectionType' => $collectionType,
                'Paths' => $paths,
                'RefreshLibrary' => $refreshLibrary,
            ];
            $libraryOptions = $this->newLibraryOptions($collectionType, $paths);
            if ($libraryOptions !== null) {
                $payload['LibraryOptions'] = $libraryOptions;
            }

            $createAttempted = true;
            $response = $this->client(withoutRedirecting: true)->post('/Library/VirtualFolders', $payload);

            if ($response->serverError()) {
                $reconciledLibrary = $this->fetchLibraries(withoutRedirecting: true, failClosed: true)
                    ->first($matchesRequest);

                return $reconciledLibrary === null
                    ? $this->libraryResult(
                        false,
                        true,
                        'Emby library request has an unknown outcome.',
                    )
                    : $this->libraryResult(
                        true,
                        true,
                        'Emby library creation was confirmed from inventory.',
                        $reconciledLibrary,
                    );
            }

            if (! $response->successful()) {
                return $this->libraryResult(false, false, 'Emby rejected the library request.');
            }

            $createdLibrary = $this->fetchLibraries(withoutRedirecting: true, failClosed: true)->first($matchesRequest);

            return $this->libraryResult(
                true,
                true,
                'Emby library created.',
                $createdLibrary,
            );
        } catch (Exception $exception) {
            Log::warning('EmbyJellyfinService: Library creation failed', [
                'integration_id' => $this->integration->id,
                'exception' => $exception::class,
            ]);

            if ($createAttempted) {
                try {
                    $reconciledLibrary = $this->fetchLibraries(withoutRedirecting: true, failClosed: true)
                        ->first($matchesRequest);
                    if ($reconciledLibrary !== null) {
                        return $this->libraryResult(
                            true,
                            true,
                            'Emby library creation was confirmed from inventory.',
                            $reconciledLibrary,
                        );
                    }
                } catch (Exception) {
                    // The create outcome remains ambiguous until a later inventory reconcile.
                }
            }

            return $this->libraryResult(
                false,
                $createAttempted,
                $createAttempted
                    ? 'Emby library request has an unknown outcome.'
                    : 'Emby library request failed before creation.',
            );
        }
    }

    /**
     * Build the LibraryOptions Emby's own web UI sends when adding a library.
     * Without them, an API-created library has no TypeOptions, so every
     * metadata and image downloader is off and items never get artwork or
     * online metadata. Returns null when discovery fails, keeping the
     * previous options-less create as the fallback.
     *
     * @param  list<string>  $paths
     * @return array<string, mixed>|null
     */
    private function newLibraryOptions(string $collectionType, array $paths): ?array
    {
        try {
            $response = $this->client(withoutRedirecting: true)->get('/Libraries/AvailableOptions', [
                'LibraryContentType' => $collectionType,
                'IsNewLibrary' => 'true',
            ]);
        } catch (Exception $exception) {
            Log::warning('EmbyJellyfinService: Library options discovery failed', [
                'integration_id' => $this->integration->id,
                'exception' => $exception::class,
            ]);

            return null;
        }

        $available = $response->json();
        if (! $response->successful() || ! is_array($available) || ! is_array($available['TypeOptions'] ?? null)) {
            return null;
        }

        $enabledNames = fn (mixed $fetchers): array => collect(is_array($fetchers) ? $fetchers : [])
            ->filter(fn (mixed $fetcher): bool => is_array($fetcher)
                && is_string($fetcher['Name'] ?? null)
                && ($fetcher['DefaultEnabled'] ?? false) === true)
            ->pluck('Name')
            ->all();

        $typeOptions = collect($available['TypeOptions'])
            ->filter(fn (mixed $typeOption): bool => is_array($typeOption) && is_string($typeOption['Type'] ?? null))
            ->map(fn (array $typeOption): array => [
                'Type' => $typeOption['Type'],
                'MetadataFetchers' => $enabledNames($typeOption['MetadataFetchers'] ?? null),
                'MetadataFetcherOrder' => [],
                'ImageFetchers' => $enabledNames($typeOption['ImageFetchers'] ?? null),
                'ImageFetcherOrder' => [],
                'ImageOptions' => [],
            ])
            ->values()
            ->all();

        if ($typeOptions === []) {
            return null;
        }

        $defaults = is_array($available['DefaultLibraryOptions'] ?? null) ? $available['DefaultLibraryOptions'] : [];

        return array_replace($defaults, [
            'PathInfos' => array_map(fn (string $path): array => ['Path' => $path], $paths),
            'TypeOptions' => $typeOptions,
        ]);
    }

    /**
     * Build the standard createLibrary() result shape, so every return path
     * carries the same keys (including 'drift') instead of each branch
     * assembling its own array and risking an omitted key.
     *
     * @param  array<string, mixed>|null  $library
     * @return array{success: bool, created: bool, message: string, library: array<string, mixed>|null, drift: bool}
     */
    private function libraryResult(
        bool $success,
        bool $created,
        string $message,
        ?array $library = null,
        bool $drift = false,
    ): array {
        return [
            'success' => $success,
            'created' => $created,
            'message' => $message,
            'library' => $library,
            'drift' => $drift,
        ];
    }

    /**
     * Fetch all movies from the media server.
     * If specific libraries are selected, only fetches from those libraries.
     *
     * @return Collection<int, array>
     */
    public function fetchMovies(): Collection
    {
        return $this->fetchLibraryItems([
            'IncludeItemTypes' => 'Movie',
            'Recursive' => 'true',
            'Fields' => 'Genres,Path,MediaSources,Overview,CommunityRating,OfficialRating,ProductionYear,RunTimeTicks,People,OriginalTitle,PremiereDate,ProductionLocations,Studios,ProviderIds,DateCreated',
            'EnableImages' => 'true',
            'ImageTypeLimit' => 1,
        ], $this->integration->getImportLibraryIdsForType('movies'), 'movies');
    }

    /**
     * Fetch all series from the media server.
     * If specific libraries are selected, only fetches from those libraries.
     *
     * @return Collection<int, array>
     */
    public function fetchSeries(): Collection
    {
        return $this->fetchLibraryItems([
            'IncludeItemTypes' => 'Series',
            'Recursive' => 'true',
            'Fields' => 'Genres,Overview,CommunityRating,OfficialRating,ProductionYear',
            'EnableImages' => 'true',
            'ImageTypeLimit' => 1,
        ], $this->integration->getImportLibraryIdsForType('tvshows'), 'series');
    }

    /**
     * Fetch every item matching $params, page by page, from each selected
     * library (or the whole server when no libraries are selected).
     *
     * Throws instead of returning a partial list: the sync treats anything
     * missing from this list as removed from the server and deletes it.
     *
     * @param  array<string, mixed>  $params
     * @param  array<int, string>|null  $libraryIds
     * @return Collection<int, array>
     *
     * @throws RuntimeException
     */
    protected function fetchLibraryItems(array $params, ?array $libraryIds, string $label): Collection
    {
        $items = collect();

        foreach ($libraryIds ?? [null] as $libraryId) {
            $libraryParams = $libraryId === null ? $params : [...$params, 'ParentId' => $libraryId];
            $startIndex = 0;

            do {
                $error = null;

                try {
                    $response = $this->client()->get('/Items', $this->userScopedParams([
                        ...$libraryParams,
                        'StartIndex' => $startIndex,
                        'Limit' => self::LIBRARY_PAGE_SIZE,
                    ]));
                } catch (Exception $e) {
                    $response = null;
                    $error = $e->getMessage();
                }

                if (! $response?->successful()) {
                    $error ??= 'HTTP '.$response?->status();

                    Log::error("EmbyJellyfinService: Failed to fetch {$label}", [
                        'integration_id' => $this->integration->id,
                        'library_id' => $libraryId,
                        'start_index' => $startIndex,
                        'error' => $error,
                    ]);

                    throw new RuntimeException("Failed to fetch {$label} from the media server: {$error}");
                }

                $data = $response->json();
                $page = $data['Items'] ?? [];
                $items = $items->concat($page);
                $startIndex += count($page);
                $total = (int) ($data['TotalRecordCount'] ?? 0);
            } while (count($page) === self::LIBRARY_PAGE_SIZE && $startIndex < $total);
        }

        return $items;
    }

    /**
     * Fetch detailed metadata for a single series (includes cast, directors, etc.).
     *
     * @param  string  $seriesId  The media server's series ID
     */
    public function fetchSeriesDetails(string $seriesId): ?array
    {
        try {
            $response = $this->client()->get("/Users/{$this->getUserId()}/Items/{$seriesId}", [
                'Fields' => 'Genres,Overview,CommunityRating,OfficialRating,ProductionYear,People,ProviderIds,ExternalUrls,Studios',
            ]);

            if ($response->successful()) {
                return $response->json();
            }

            return null;
        } catch (Exception $e) {
            Log::error('MediaServerService: Error fetching series details', [
                'integration_id' => $this->integration->id,
                'series_id' => $seriesId,
                'error' => $e->getMessage(),
            ]);

            return null;
        }
    }

    /**
     * Get the user ID for API calls that require it.
     */
    protected function getUserId(): string
    {
        // User-login integrations store the signed-in user; API-key integrations fall back to the first admin
        if (! empty($this->integration->server_user_id)) {
            return $this->integration->server_user_id;
        }

        // Fallback: fetch users and use the first admin
        try {
            $response = $this->client()->get('/Users');
            if ($response->successful()) {
                $users = $response->json();
                foreach ($users as $user) {
                    if ($user['Policy']['IsAdministrator'] ?? false) {
                        return $user['Id'];
                    }
                }

                // Return first user if no admin found
                return $users[0]['Id'] ?? '';
            }
        } catch (Exception $e) {
            Log::warning('MediaServerService: Could not fetch users', ['error' => $e->getMessage()]);
        }

        return '';
    }

    /**
     * Fetch all seasons for a series.
     *
     * @param  string  $seriesId  The media server's series ID
     * @return Collection<int, array>
     */
    public function fetchSeasons(string $seriesId): Collection
    {
        try {
            $response = $this->client()->get("/Shows/{$seriesId}/Seasons", $this->userScopedParams([
                'Fields' => 'Overview',
            ]));

            if ($response->successful()) {
                $data = $response->json();

                return collect($data['Items'] ?? []);
            }

            throw new RuntimeException('HTTP '.$response->status());
        } catch (Exception $e) {
            Log::error('MediaServerService: Error fetching seasons', [
                'integration_id' => $this->integration->id,
                'series_id' => $seriesId,
                'error' => $e->getMessage(),
            ]);

            throw new RuntimeException("Failed to fetch seasons from the media server: {$e->getMessage()}", previous: $e);
        }
    }

    /**
     * Fetch all episodes for a series (or optionally a specific season).
     *
     * @param  string  $seriesId  The media server's series ID
     * @param  string|null  $seasonId  Optional season ID to filter by
     * @return Collection<int, array>
     */
    public function fetchEpisodes(string $seriesId, ?string $seasonId = null): Collection
    {
        try {
            $params = [
                'Fields' => 'Path,MediaSources,Overview,RunTimeTicks,DateCreated,ProviderIds',
            ];

            if ($seasonId) {
                $params['SeasonId'] = $seasonId;
            }

            $response = $this->client()->get("/Shows/{$seriesId}/Episodes", $this->userScopedParams($params));

            if ($response->successful()) {
                $data = $response->json();

                return collect($data['Items'] ?? []);
            }

            throw new RuntimeException('HTTP '.$response->status());
        } catch (Exception $e) {
            Log::error('MediaServerService: Error fetching episodes', [
                'integration_id' => $this->integration->id,
                'series_id' => $seriesId,
                'season_id' => $seasonId,
                'error' => $e->getMessage(),
            ]);

            throw new RuntimeException("Failed to fetch episodes from the media server: {$e->getMessage()}", previous: $e);
        }
    }

    /**
     * Get the proxy stream URL for an item (hides API key from clients).
     *
     * @param  string  $itemId  The media server's item ID
     * @param  string  $container  The container format (e.g., 'mp4', 'mkv', 'ts')
     */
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
     * Resolve an Emby/Jellyfin audio or subtitle stream index from a user preference.
     *
     * @param  array<string, mixed>  $mediaSources
     */
    protected function resolvePreferredStreamIndex(array $mediaSources, string $type, string $preference): ?int
    {
        $preference = trim($preference);

        if ($preference === '') {
            return null;
        }

        if (is_numeric($preference)) {
            return (int) $preference;
        }

        $normalizedPreference = strtolower($preference);
        $streams = $mediaSources[0]['MediaStreams'] ?? [];

        $typed = array_filter($streams, fn ($s) => strtolower((string) ($s['Type'] ?? '')) === strtolower($type));

        // First pass: exact match
        foreach ($typed as $stream) {
            foreach (['Language', 'DisplayLanguage', 'Title', 'DisplayTitle'] as $key) {
                if (strtolower((string) ($stream[$key] ?? '')) === $normalizedPreference) {
                    return isset($stream['Index']) ? (int) $stream['Index'] : null;
                }
            }
        }

        // Second pass: substring fallback
        foreach ($typed as $stream) {
            foreach (['Language', 'DisplayLanguage', 'Title', 'DisplayTitle'] as $key) {
                if (str_contains(strtolower((string) ($stream[$key] ?? '')), $normalizedPreference)) {
                    return isset($stream['Index']) ? (int) $stream['Index'] : null;
                }
            }
        }

        return null;
    }

    /**
     * Get the direct stream URL for an item (internal use only - contains API key).
     *
     * @param  string  $itemId  The media server's item ID
     * @param  string  $container  The container format (e.g., 'mp4', 'mkv', 'ts')
     */
    public function getDirectStreamUrl(Request $request, string $itemId, string $container = 'ts', array $transcodeOptions = []): string
    {
        $streamUrl = "{$this->baseUrl}/Videos/{$itemId}/stream.{$container}";

        // Base parameters
        $params = [
            $this->authQueryParamName() => $this->apiKey,
        ];

        // static=true means "send file as-is, no transcoding". Only disable it
        // when real server-side transcode options are present. Internal helper
        // flags (e.g. skip_plex_transcode/session_id) should not affect Emby/Jellyfin.
        $effectiveTranscodeOptions = array_diff_key($transcodeOptions, [
            'skip_plex_transcode' => true,
            'session_id' => true,
        ]);

        // When an AudioStreamIndex is active we cannot use static=true — the server
        // ignores AudioStreamIndex on a raw-file pass-through. Instead use VideoCodec=copy
        // so the server remuxes with the selected audio track while leaving the video
        // bitstream untouched (no video transcoding overhead).
        //
        // This must account for PreferredAudioTrack resolving to an index below, not just
        // a literal AudioStreamIndex on the incoming request — the network broadcast flow
        // only ever sends PreferredAudioTrack, so checking the raw request alone left this
        // permanently false and silently defeated audio-track selection.
        $audioStreamIndexRequested = $request->has('AudioStreamIndex');

        // Resolve preferred track preferences to concrete stream indexes
        $hasTrackPreference = $request->has('PreferredAudioTrack') || $request->has('PreferredSubtitleTrack');
        if ($hasTrackPreference) {
            try {
                $response = $this->client()->get("/Items/{$itemId}", $this->userScopedParams(['Fields' => 'MediaSources']));

                if ($response->successful()) {
                    $mediaSources = $response->json('MediaSources') ?? [];

                    if ($request->has('PreferredAudioTrack')) {
                        $index = $this->resolvePreferredStreamIndex(
                            $mediaSources,
                            'Audio',
                            (string) $request->input('PreferredAudioTrack')
                        );

                        if ($index !== null) {
                            $params['AudioStreamIndex'] = $index;
                            $audioStreamIndexRequested = true;
                        }
                    }

                    if ($request->has('PreferredSubtitleTrack')) {
                        $index = $this->resolvePreferredStreamIndex(
                            $mediaSources,
                            'Subtitle',
                            (string) $request->input('PreferredSubtitleTrack')
                        );

                        if ($index !== null) {
                            $params['SubtitleStreamIndex'] = $index;
                        }
                    }
                }
            } catch (Exception $e) {
                Log::warning('EmbyJellyfinService: failed to resolve preferred track', [
                    'item_id' => $itemId,
                    'error' => $e->getMessage(),
                ]);
            }
        }

        // Forward relevant parameters from the incoming request (explicit indexes take precedence)
        $forwardParams = ['StartTimeTicks', 'AudioStreamIndex', 'SubtitleStreamIndex'];
        foreach ($forwardParams as $param) {
            if ($request->has($param)) {
                $params[$param] = $request->input($param);
            }
        }

        if (empty($effectiveTranscodeOptions) && ! $audioStreamIndexRequested) {
            $params['static'] = 'true';
        }

        // Copy video stream when audio selection is active without a full Server transcode.
        // This avoids re-encoding the video while still letting Emby/Jellyfin pick the
        // right audio track.
        if ($audioStreamIndexRequested && empty($effectiveTranscodeOptions)) {
            $params['VideoCodec'] = 'copy';
        }

        // Include transcode options (VideoBitrate, AudioBitrate, MaxWidth, MaxHeight) if requested
        if (! empty($effectiveTranscodeOptions)) {
            if (isset($effectiveTranscodeOptions['video_bitrate'])) {
                $params['VideoBitrate'] = (string) $effectiveTranscodeOptions['video_bitrate'];
            }
            if (isset($effectiveTranscodeOptions['audio_bitrate'])) {
                $params['AudioBitrate'] = (string) $effectiveTranscodeOptions['audio_bitrate'];
            }
            if (isset($effectiveTranscodeOptions['max_width'])) {
                $params['MaxWidth'] = (int) $effectiveTranscodeOptions['max_width'];
            }
            if (isset($effectiveTranscodeOptions['max_height'])) {
                $params['MaxHeight'] = (int) $effectiveTranscodeOptions['max_height'];
            }

            // Optional codec/preset hints
            if (! empty($effectiveTranscodeOptions['video_codec'])) {
                $params['VideoCodec'] = $effectiveTranscodeOptions['video_codec'];
            }
            if (! empty($effectiveTranscodeOptions['audio_codec'])) {
                $params['AudioCodec'] = $effectiveTranscodeOptions['audio_codec'];
            }
            if (! empty($effectiveTranscodeOptions['preset'])) {
                $params['EncoderPreset'] = $effectiveTranscodeOptions['preset'];
            }
        }

        // Return the full URL with query parameters
        return $streamUrl.'?'.http_build_query($params);
    }

    /**
     * Get the proxy image URL for an item (hides API key from clients).
     *
     * @param  string  $itemId  The media server's item ID
     * @param  string  $imageType  Image type: 'Primary', 'Backdrop', 'Logo', etc.
     */
    public function getImageUrl(string $itemId, string $imageType = 'Primary'): string
    {
        // Use proxy URL to hide API key from external clients
        return MediaServerProxyController::generateImageProxyUrl(
            $this->integration->id,
            $itemId,
            $imageType
        );
    }

    /**
     * Get the direct image URL for an item (internal use only - contains API key).
     *
     * @param  string  $itemId  The media server's item ID
     * @param  string  $imageType  Image type: 'Primary', 'Backdrop', 'Logo', etc.
     * @param  int|null  $maxWidth  Have the server downscale to this width (never upscales)
     */
    public function getDirectImageUrl(string $itemId, string $imageType = 'Primary', ?int $maxWidth = null): string
    {
        $url = "{$this->baseUrl}/Items/{$itemId}/Images/{$imageType}?".$this->authQueryParamName()."={$this->apiKey}";

        return $maxWidth ? "{$url}&maxWidth={$maxWidth}" : $url;
    }

    /**
     * Extract genres from an item, respecting the genre_handling setting.
     *
     * @param  array  $item  The item data from the API
     * @return array List of genre names
     */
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

    /**
     * Get the container extension from media sources.
     *
     * @param  array  $item  The item data from the API
     */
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

    /**
     * Convert runtime ticks to seconds.
     *
     * @param  int|null  $ticks  Runtime in ticks (100-nanosecond intervals)
     * @return int|null Runtime in seconds
     */
    public function ticksToSeconds(?int $ticks): ?int
    {
        if ($ticks === null) {
            return null;
        }

        // 10,000,000 ticks = 1 second
        return (int) ($ticks / 10000000);
    }

    /**
     * Trigger a library refresh/scan on the media server.
     *
     * @return array{success: bool, message: string}
     */
    public function refreshLibrary(): array
    {
        // /Library/Refresh is admin-only; a user-login session would just get a 403.
        if ($this->integration->usesUserLogin()) {
            return [
                'success' => false,
                'message' => __('Library refresh requires an administrator API key. This integration signs in as a server user.'),
            ];
        }

        try {
            // Both Emby and Jellyfin use the same endpoint for library refresh
            $response = $this->client()->post('/Library/Refresh');

            if ($response->successful()) {
                Log::info('EmbyJellyfinService: Library refresh triggered', [
                    'integration_id' => $this->integration->id,
                    'server_name' => $this->integration->name,
                ]);

                return [
                    'success' => true,
                    'message' => 'Library refresh triggered successfully',
                ];
            }

            Log::warning('EmbyJellyfinService: Failed to trigger library refresh', [
                'integration_id' => $this->integration->id,
                'status' => $response->status(),
                'body' => $response->body(),
            ]);

            return [
                'success' => false,
                'message' => 'Server returned status: '.$response->status(),
            ];
        } catch (Exception $e) {
            Log::error('EmbyJellyfinService: Error triggering library refresh', [
                'integration_id' => $this->integration->id,
                'error' => $e->getMessage(),
            ]);

            return [
                'success' => false,
                'message' => 'Failed to trigger refresh: '.$e->getMessage(),
            ];
        }
    }

    /**
     * Fetch an item's MediaStreams, retrying briefly on an empty/incomplete result.
     *
     * Emby/Jellyfin's /Items endpoint has been observed to momentarily return a
     * successful response with no MediaStreams for a perfectly valid item —
     * apparently under concurrent API load (e.g. while the same server is also
     * serving a live transcode). Http::retry() on the client only covers
     * connection failures and 4xx/5xx responses; it does nothing for a "200 OK
     * but empty" response, which is what this guards against. This matters
     * most for the proxy auto-transition path, where subtitle/audio-language
     * resolution for the next programme runs exactly once, far ahead of when
     * it's used — a single silent miss here loses subtitles/audio-language for
     * an entire programme with nothing to catch it.
     *
     * Returns null (and logs a warning) if no usable item could be fetched.
     */
    protected function fetchItemWithMediaStreams(string $itemId, int $attempts = 3): ?array
    {
        for ($attempt = 1; $attempt <= $attempts; $attempt++) {
            // Emby/Jellyfin requires /Items?Ids={id} — the /Items/{id} form 404s on some versions.
            $response = $this->client()->get('/Items', $this->userScopedParams([
                'Ids' => $itemId,
                // RunTimeTicks lets getStreamByteSize() return runtime alongside the byte
                // size in a single backend round-trip. Other callers (subtitles, audio
                // stream lookup) ignore this field.
                'fields' => 'MediaStreams,RunTimeTicks',
            ]));

            if ($response->successful()) {
                $item = ($response->json('Items') ?? [])[0] ?? null;

                if ($item && ! empty($item['MediaStreams'])) {
                    return $item;
                }
            }

            if ($attempt < $attempts) {
                usleep(300_000);
            }
        }

        Log::warning('EmbyJellyfinService: /Items returned no usable MediaStreams after retries', [
            'item_id' => $itemId,
            'attempts' => $attempts,
        ]);

        return null;
    }

    /**
     * Return the first available text-based subtitle stream for the item, or null if none
     * exists. Covers both embedded and external (sidecar file) subtitle streams — this is
     * Emby/Jellyfin's own metadata, which knows about external subtitles that a raw ffprobe
     * of the video file itself can never see.
     *
     * When $seekSeconds > 0 the URL is built with a startPositionTicks path segment
     * (/Subtitles/{index}/{ticks}/Stream.{format}) so Emby/Jellyfin rebases the cue timestamps
     * to zero at that content-time. This mirrors the video stream's own StartTimeTicks seek so
     * both share a single timeline origin — the subtitle then needs no further seeking in the
     * proxy (server_seeked = true), which is what keeps subtitles locked to the video on a
     * resumed/mid-programme broadcast.
     *
     * @return array{url: string, language: ?string, server_seeked: bool}|null
     */
    public function getSubtitleUrl(string $itemId, int $seekSeconds = 0, ?string $preferredLanguage = null): ?array
    {
        try {
            $item = $this->fetchItemWithMediaStreams($itemId);

            if (! $item) {
                return null;
            }

            $mediaSourceId = $item['MediaSources'][0]['Id'] ?? null;

            if (! $mediaSourceId) {
                Log::warning('EmbyJellyfinService: item has MediaStreams but no MediaSources, cannot build subtitle URL', [
                    'item_id' => $itemId,
                ]);

                return null;
            }

            $streams = $item['MediaStreams'] ?? [];

            // Bitmap subtitle formats (PGS, VobSub) can't be converted to WebVTT —
            // ffmpeg's webvtt encoder only supports text-to-text conversion.
            $textStreams = array_values(array_filter(
                $streams,
                fn (array $s): bool => ($s['Type'] ?? '') === 'Subtitle' && ($s['IsTextSubtitleStream'] ?? false)
            ));

            // A per-item override resolves (see NetworkBroadcastService::resolveTrackPreference)
            // to a numeric type-relative position — the same "Nth embedded subtitle stream,
            // counting bitmap ones too" position getAvailableTracks() reports — not a language
            // code, even though this parameter carries the network-level default's language when
            // no per-item override exists. Resolve that position the same way getAvailableTracks()
            // does before falling back to language matching, otherwise a numeric position like
            // "1" never matches any Language field and silently falls through to the first
            // stream regardless of what was actually picked.
            $stream = null;
            if ($preferredLanguage !== null && trim($preferredLanguage) !== '' && ctype_digit(trim($preferredLanguage))) {
                $targetPosition = (int) trim($preferredLanguage);
                $position = 0;
                foreach ($streams as $candidate) {
                    if (($candidate['Type'] ?? '') !== 'Subtitle' || ($candidate['IsExternal'] ?? false)) {
                        continue;
                    }
                    if ($position === $targetPosition && ($candidate['IsTextSubtitleStream'] ?? false)) {
                        $stream = $candidate;
                        break;
                    }
                    $position++;
                }
            }

            // Prefer the stream matching the requested language; fall back to the first
            // text stream when nothing matches (or no preference was given) so subtitles
            // are still offered instead of silently disabled.
            if ($stream === null && $preferredLanguage !== null && trim($preferredLanguage) !== '') {
                $normalized = strtolower(trim($preferredLanguage));
                foreach ($textStreams as $candidate) {
                    if (strtolower((string) ($candidate['Language'] ?? '')) === $normalized) {
                        $stream = $candidate;
                        break;
                    }
                }
            }
            $stream ??= $textStreams[0] ?? null;

            if ($stream) {
                $index = $stream['Index'];
                $format = $stream['Codec'] ?? 'srt';

                // Insert the startPositionTicks path segment so Emby/Jellyfin rebases the
                // subtitle cues to zero at the seek point, exactly like StartTimeTicks does
                // for the video. Ticks are 100-nanosecond intervals.
                $seekPath = $seekSeconds > 0 ? ($seekSeconds * 10_000_000).'/' : '';

                return [
                    'url' => "{$this->baseUrl}/Videos/{$itemId}/{$mediaSourceId}/Subtitles/{$index}/{$seekPath}Stream.{$format}?".$this->authQueryParamName()."={$this->apiKey}",
                    'language' => $stream['Language'] ?? null,
                    'server_seeked' => $seekSeconds > 0,
                ];
            }
        } catch (Exception $e) {
            Log::warning('EmbyJellyfinService: Failed to look up subtitle URL', [
                'item_id' => $itemId,
                'error' => $e->getMessage(),
            ]);
        }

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
            $item = $this->fetchItemWithMediaStreams($itemId);

            if (! $item) {
                return $empty;
            }

            $streams = $item['MediaStreams'] ?? [];
            $tracks = ['audio' => [], 'subtitle' => []];
            // Tracks the type-relative position FFmpeg itself would assign via
            // `0:a:N`/`0:s:N` — incremented for every embedded stream of that type,
            // including ones we don't offer as a pick (e.g. a bitmap subtitle). FFmpeg
            // addresses raw container stream slots regardless of codec, so a bitmap
            // stream sitting between two text subtitle streams still occupies a slot;
            // skipping it from this counter (as an earlier version did) desynced every
            // later text stream's stored position from what FFmpeg actually sees,
            // silently selecting the wrong subtitle track.
            $positionByType = ['audio' => 0, 'subtitle' => 0];

            foreach ($streams as $stream) {
                $type = strtolower((string) ($stream['Type'] ?? ''));
                if ($type !== 'audio' && $type !== 'subtitle') {
                    continue;
                }

                // External streams (a sidecar subtitle/audio file sitting next to the
                // video, not muxed into it) can never be reached via FFmpeg's
                // `-map 0:s:{N}?`/`-map 0:a:{N}?` type-relative addressing when opening
                // the raw file directly — that only sees streams actually embedded in
                // the container, so these never occupy one of its position slots either.
                if ($stream['IsExternal'] ?? false) {
                    continue;
                }

                $position = $positionByType[$type]++;

                // Bitmap subtitle formats (PGS/VobSub — common on Blu-ray rips) can't
                // be converted to WebVTT, FFmpeg's default HLS subtitle codec (text-to-text
                // or bitmap-to-bitmap only). Mapping one for Direct/Local's embedded
                // subtitle output crashes FFmpeg outright ("Subtitle encoding currently
                // only possible from text to text or bitmap to bitmap") rather than
                // degrading gracefully — confirmed against a real broadcast. Same
                // IsTextSubtitleStream check getSubtitleUrl() already uses. Excluded from
                // the offered list (after claiming its position slot above), not from
                // the counting itself.
                if ($type === 'subtitle' && ! ($stream['IsTextSubtitleStream'] ?? false)) {
                    continue;
                }

                $language = $stream['Language'] ?? null;
                $label = $stream['DisplayTitle'] ?? $stream['Title'] ?? ($language ?? 'Unknown');

                $tracks[$type][] = [
                    'index' => "{$position}:{$stream['Index']}",
                    'label' => $label,
                    'language' => $language,
                ];
            }

            return $tracks;
        } catch (Exception $e) {
            Log::warning('EmbyJellyfinService: Failed to list available tracks', [
                'item_id' => $itemId,
                'error' => $e->getMessage(),
            ]);

            return $empty;
        }
    }

    /**
     * Return the byte size of the item's static stream and its runtime, or null if
     * either is unavailable. Cached per item+server — the static stream URL is
     * content-addressed by item ID, so the size is stable for the lifetime of the item.
     *
     * The byte size comes from a HEAD against /Videos/{id}/stream.ts with the same
     * query string shape getDirectStreamUrl() uses for a static raw pass-through
     * (static=true, no StartTimeTicks/VideoCodec=copy). The runtime comes from
     * RunTimeTicks on the item. Together they let callers compute an HTTP Range
     * offset that aligns ffmpeg's input -ss with the server-side-seeked static URL.
     */
    public function getStreamByteSize(string $itemId): ?array
    {
        $cacheKey = $itemId.':'.$this->baseUrl;
        if (isset(self::$streamByteSizeCache[$cacheKey])) {
            return self::$streamByteSizeCache[$cacheKey];
        }

        try {
            // Jellyfin authenticates through the Authorization header alone:
            // pairing it with an auth query parameter is rejected by Jellyfin
            // 12. Emby keeps its historical header + api_key query combination.
            $query = ['static' => 'true'];
            if (! $this->integration->isJellyfin()) {
                $query['api_key'] = $this->apiKey;
            }

            $response = Http::baseUrl($this->baseUrl)
                ->timeout(10)
                ->withHeaders($this->authHeaders())
                ->head('/Videos/'.$itemId.'/stream.ts', $query);

            if (! $response->successful()) {
                return null;
            }

            $bytes = $response->header('Content-Length');
            if ($bytes === null || $bytes === '' || ! is_numeric($bytes)) {
                return null;
            }

            $bytes = (int) $bytes;

            $item = $this->fetchItemWithMediaStreams($itemId);
            $runtimeTicks = isset($item['RunTimeTicks']) ? (int) $item['RunTimeTicks'] : null;
            $runtimeSeconds = $runtimeTicks !== null ? $runtimeTicks / 10_000_000.0 : null;

            $meta = [
                'bytes' => $bytes,
                'runtime_ticks' => $runtimeTicks,
                'runtime_seconds' => $runtimeSeconds,
            ];

            self::$streamByteSizeCache[$cacheKey] = $meta;

            return $meta;
        } catch (Exception $e) {
            Log::warning('EmbyJellyfinService: Failed to read stream byte size', [
                'item_id' => $itemId,
                'error' => $e->getMessage(),
            ]);

            return null;
        }
    }
}
