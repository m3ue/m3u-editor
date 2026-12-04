<?php

namespace App\Models;

use App\Enums\PlaylistSourceType;
use App\Enums\Status;
use Illuminate\Database\Eloquent\Builder;
use Illuminate\Database\Eloquent\Factories\HasFactory;
use Illuminate\Database\Eloquent\Model;
use Illuminate\Database\Eloquent\Relations\BelongsTo;
use Illuminate\Database\Eloquent\Relations\HasMany;
use Illuminate\Database\Eloquent\Relations\HasManyThrough;
use Illuminate\Support\Str;

class MediaServerIntegration extends Model
{
    use HasFactory;

    /**
     * The attributes that should have default values.
     *
     * @var array
     */
    protected $attributes = [
        'port' => 8096,
        'enabled' => true,
        'ssl' => false,
        'genre_handling' => 'primary',
        'import_movies' => true,
        'import_series' => true,
        'auto_sync' => true,
        'status' => 'idle',
        'progress' => 0,
        'movie_progress' => 0,
        'series_progress' => 0,
        'total_movies' => 0,
        'total_series' => 0,
        'metadata_source' => 'tmdb',
        'auto_fetch_metadata' => true,
        'scan_recursive' => true,
        'skip_ssl_verify' => false,
        'use_torrent_parser' => false,
        'plex_management_enabled' => false,
        'auth_method' => 'api_key',
    ];

    /**
     * The attributes that should be cast to native types.
     *
     * @var array
     */
    protected $casts = [
        'id' => 'integer',
        'port' => 'integer',
        'enabled' => 'boolean',
        'ssl' => 'boolean',
        'import_movies' => 'boolean',
        'import_series' => 'boolean',
        'auto_sync' => 'boolean',
        'last_synced_at' => 'datetime',
        'sync_stats' => 'array',
        'user_id' => 'integer',
        'playlist_id' => 'integer',
        'progress' => 'integer',
        'movie_progress' => 'integer',
        'series_progress' => 'integer',
        'total_movies' => 'integer',
        'total_series' => 'integer',
        'available_libraries' => 'array',
        'selected_library_ids' => 'array',
        'local_media_paths' => 'array',
        'video_extensions' => 'array',
        'scan_recursive' => 'boolean',
        'skip_ssl_verify' => 'boolean',
        'use_torrent_parser' => 'boolean',
        'auto_fetch_metadata' => 'boolean',
        'plex_management_enabled' => 'boolean',
        'plex_dvr_tuners' => 'array',
        'aiostreams_catalogs' => 'array',
        'aiostreams_enable_all_catalogs' => 'boolean',
        'aiostreams_selected_catalog_ids' => 'array',
        'aiostreams_meta_id_prefixes' => 'array',
        'aiostreams_tmdb_enrich' => 'boolean',
        'emby_publisher_writable_paths' => 'array',
        'emby_publisher_capabilities_updated_at' => 'datetime',
        'emby_managed_setup_binding_id' => 'integer',
        'emby_managed_setup_capability_version' => 'integer',
        'emby_managed_setup_contract_version' => 'integer',
    ];

    /**
     * The attributes that should be hidden for serialization.
     *
     * @var array
     */
    protected $hidden = [
        'api_key',
        'webdav_username',
        'webdav_password',
    ];

    /**
     * Get the user that owns this integration.
     */
    public function user(): BelongsTo
    {
        return $this->belongsTo(User::class);
    }

    public function aiostreamsMovieProfile(): BelongsTo
    {
        return $this->belongsTo(AioStreamsMatchProfile::class, 'aiostreams_movie_profile_id');
    }

    public function aiostreamsSeriesProfile(): BelongsTo
    {
        return $this->belongsTo(AioStreamsMatchProfile::class, 'aiostreams_series_profile_id');
    }

    public function embyLibraryMappings(): HasMany
    {
        return $this->hasMany(EmbyLibraryMapping::class);
    }

    /**
     * Get the playlist associated with this integration.
     * Content synced from the media server is stored in this playlist.
     */
    public function playlist(): BelongsTo
    {
        return $this->belongsTo(Playlist::class);
    }

    /**
     * Get the playlist associated with this integration, creating it if it
     * doesn't exist yet. Shared by SyncMediaServer (library sync) and the
     * AIOStreams "Add to Library" flow, which needs a target playlist to
     * attach content to even when a full sync has never run.
     */
    public function getOrCreatePlaylist(): Playlist
    {
        if ($this->playlist_id && $this->playlist) {
            return $this->playlist;
        }

        $sourceType = match ($this->type) {
            'emby' => PlaylistSourceType::Emby,
            'jellyfin' => PlaylistSourceType::Jellyfin,
            'plex' => PlaylistSourceType::Plex,
            'local', 'webdav' => PlaylistSourceType::LocalMedia,
            'aiostreams' => PlaylistSourceType::AIOStreams,
            default => PlaylistSourceType::M3u,
        };

        $url = $this->usesLocalPathConfig()
            ? 'local://'.$this->name
            : $this->base_url;

        $playlist = Playlist::createQuietly([
            'uuid' => Str::orderedUuid()->toString(),
            'name' => $this->name,
            'url' => $url,
            'user_id' => $this->user_id,
            'source_type' => $sourceType,
            'status' => Status::Processing,
            'auto_sync' => false,
            'user_agent' => 'M3U-Editor-MediaServer-Sync/1.0',
            'id_channel_by' => 'stream_id',
        ]);

        $this->update(['playlist_id' => $playlist->id]);

        return $playlist;
    }

    /**
     * Get the channels (VOD movies) through the associated playlist.
     */
    public function channels(): HasManyThrough
    {
        return $this->hasManyThrough(
            Channel::class,
            Playlist::class,
            'id',
            'playlist_id',
            'playlist_id',
            'id'
        );
    }

    /**
     * Get the series through the associated playlist.
     */
    public function series(): HasManyThrough
    {
        return $this->hasManyThrough(
            Series::class,
            Playlist::class,
            'id',
            'playlist_id',
            'playlist_id',
            'id'
        );
    }

    /**
     * Get the base URL for the media server.
     */
    public function getBaseUrlAttribute(): string
    {
        $protocol = $this->ssl ? 'https' : 'http';
        $host = str_contains((string) $this->host, ':')
            ? '['.trim((string) $this->host, '[]').']'
            : $this->host;

        return "{$protocol}://{$host}:{$this->port}";
    }

    /**
     * Check if this is an Emby server.
     */
    public function isEmby(): bool
    {
        return $this->type === 'emby';
    }

    /**
     * Whether a string is safe to store/advertise as an Emby publisher
     * writable path: an absolute path (Unix, Windows drive, or UNC), within
     * length/byte bounds, and free of traversal or ambiguous separators.
     *
     * These paths live on the companion app's (Emby) host, never on
     * m3u-editor's own filesystem, so there is no local root to resolve
     * against via realpath() — this is a shape/sanity check, not a
     * filesystem-boundary check. Shared by this model's own getter (paths
     * already stored) and XtreamApiController::registerManagedLibraryPublisher()
     * (paths a companion app is registering), so both enforce identical rules.
     */
    public static function isSafeWritablePath(string $path): bool
    {
        return static::parseRemoteAbsolutePath($path) !== null;
    }

    public static function isPathWithinWritableRoot(string $path, string $writableRoot): bool
    {
        $parsedPath = static::parseRemoteAbsolutePath($path);
        $parsedRoot = static::parseRemoteAbsolutePath($writableRoot);

        if ($parsedPath === null || $parsedRoot === null || $parsedPath['style'] !== $parsedRoot['style']) {
            return false;
        }

        if (count($parsedRoot['segments']) > count($parsedPath['segments'])) {
            return false;
        }

        return array_slice($parsedPath['segments'], 0, count($parsedRoot['segments'])) === $parsedRoot['segments'];
    }

    /**
     * @param  list<string>  $writableRoots
     */
    public static function isPathWithinAnyWritableRoot(string $path, array $writableRoots): bool
    {
        foreach ($writableRoots as $writableRoot) {
            if (static::isPathWithinWritableRoot($path, $writableRoot)) {
                return true;
            }
        }

        return false;
    }

    /**
     * @return array{style: 'unix'|'windows', segments: list<string>}|null
     */
    private static function parseRemoteAbsolutePath(string $path): ?array
    {
        if ($path === '' || strlen($path) > 1024 || trim($path) !== $path
            || preg_match('/[\x00-\x1F\x7F]/', $path) === 1
            || preg_match('/^[A-Za-z][A-Za-z0-9+.-]*:\/\//', $path) === 1) {
            return null;
        }

        if (str_starts_with($path, '\\\\') || str_starts_with($path, '//')) {
            if (preg_match('/^[\/\\\\]{3}/', $path) === 1) {
                return null;
            }

            $body = substr($path, 2);
            if ($body === '' || preg_match('/[\/\\\\]{2,}/', $body) === 1) {
                return null;
            }
            $body = rtrim($body, '/\\');

            $segments = preg_split('/[\/\\\\]/', $body);
            if ($segments === false || count($segments) < 2 || static::hasTraversalSegment($segments)
                || static::hasInvalidWindowsSegment($segments)) {
                return null;
            }

            return [
                'style' => 'windows',
                'segments' => array_map(mb_strtolower(...), $segments),
            ];
        }

        if (preg_match('/^[A-Za-z]:[\/\\\\]/', $path) === 1) {
            $body = substr($path, 3);
            if (preg_match('/[\/\\\\]{2,}/', $body) === 1) {
                return null;
            }
            $body = rtrim($body, '/\\');

            $segments = $body === '' ? [] : preg_split('/[\/\\\\]/', $body);
            if ($segments === false || static::hasTraversalSegment($segments)
                || static::hasInvalidWindowsSegment($segments)) {
                return null;
            }

            return [
                'style' => 'windows',
                'segments' => [mb_strtolower(substr($path, 0, 2)), ...array_map(mb_strtolower(...), $segments)],
            ];
        }

        if (! str_starts_with($path, '/') || str_contains($path, '\\')) {
            return null;
        }

        $body = trim($path, '/');
        if (preg_match('/\/{2,}/', $path) === 1) {
            return null;
        }

        $segments = $body === '' ? [] : explode('/', $body);
        if (static::hasTraversalSegment($segments)) {
            return null;
        }

        return [
            'style' => 'unix',
            'segments' => $segments,
        ];
    }

    /** @param list<string> $segments */
    private static function hasTraversalSegment(array $segments): bool
    {
        return in_array('.', $segments, true) || in_array('..', $segments, true);
    }

    /** @param list<string> $segments */
    private static function hasInvalidWindowsSegment(array $segments): bool
    {
        static $reservedNames = [
            'con', 'prn', 'aux', 'nul',
            'com1', 'com2', 'com3', 'com4', 'com5', 'com6', 'com7', 'com8', 'com9',
            'lpt1', 'lpt2', 'lpt3', 'lpt4', 'lpt5', 'lpt6', 'lpt7', 'lpt8', 'lpt9',
        ];

        foreach ($segments as $segment) {
            if ($segment === ''
                || preg_match('/[<>:"|?*]/', $segment) === 1
                || str_ends_with($segment, '.') || str_ends_with($segment, ' ')) {
                return true;
            }

            $baseName = strtolower(explode('.', $segment, 2)[0]);
            if (in_array($baseName, $reservedNames, true)) {
                return true;
            }
        }

        return false;
    }

    /**
     * @return list<string>
     */
    public function getEmbyPublisherWritablePaths(): array
    {
        $paths = [];

        if (is_string($this->emby_managed_setup_root)) {
            $managedRoot = trim($this->emby_managed_setup_root);

            if (static::isSafeWritablePath($managedRoot)) {
                $paths[$managedRoot] = $managedRoot;
            }
        }

        foreach (array_slice($this->emby_publisher_writable_paths ?? [], 0, 50) as $path) {
            if (! is_string($path)) {
                continue;
            }

            $path = trim($path);

            if (! static::isSafeWritablePath($path)) {
                continue;
            }

            $paths[$path] = $path;
        }

        return array_values($paths);
    }

    /**
     * Check if this is a Jellyfin server.
     */
    public function isJellyfin(): bool
    {
        return $this->type === 'jellyfin';
    }

    /**
     * Whether this Emby/Jellyfin integration authenticates as a regular
     * (possibly non-admin) server user via username and password, rather
     * than with an admin-generated API key. Admin-only endpoints (library
     * management, library refresh) are unavailable in this mode, and
     * library/item queries are scoped to server_user_id.
     */
    public function usesUserLogin(): bool
    {
        return ($this->isEmby() || $this->isJellyfin())
            && $this->auth_method === 'user';
    }

    /**
     * Check if this is a Plex server.
     */
    public function isPlex(): bool
    {
        return $this->type === 'plex';
    }

    /**
     * Check if this is a local media integration.
     */
    public function isLocal(): bool
    {
        return $this->type === 'local';
    }

    /**
     * Check if this is a WebDAV media integration.
     */
    public function isWebDav(): bool
    {
        return $this->type === 'webdav';
    }

    /**
     * Check if this is an AIOStreams integration.
     */
    public function isAioStreams(): bool
    {
        return $this->type === 'aiostreams';
    }

    /**
     * Selection key for an AIOStreams catalog. Catalog ids are only unique per
     * type, so selections are stored as "{id}_{type}".
     *
     * @param  array{id: string, type: string}  $catalog
     */
    public static function aiostreamsCatalogKey(array $catalog): string
    {
        return $catalog['id'].'_'.$catalog['type'];
    }

    /**
     * Get the base URL derived from the manifest URL (strips /manifest.json).
     */
    public function getManifestBaseUrlAttribute(): ?string
    {
        if (! $this->manifest_url) {
            return null;
        }

        return rtrim(preg_replace('#/manifest\.json$#i', '', $this->manifest_url), '/');
    }

    /**
     * Check if this integration requires network connectivity.
     * Local media does not require network connectivity.
     */
    public function requiresNetwork(): bool
    {
        return ! $this->isLocal();
    }

    /**
     * Check if this integration uses local-style path configuration.
     * Both local and webdav use the same path configuration structure.
     */
    public function usesLocalPathConfig(): bool
    {
        return $this->isLocal() || $this->isWebDav();
    }

    /**
     * Check if this integration is a Stremio-protocol addon (no library sync).
     */
    public function isAddonType(): bool
    {
        return $this->isAioStreams();
    }

    /**
     * Get the configured local media paths for a specific type.
     *
     * @param  string|null  $type  'movies' or 'tvshows', null for all
     * @return array<array{path: string, type: string, name: string}>
     */
    public function getLocalMediaPathsForType(?string $type = null): array
    {
        $paths = $this->local_media_paths ?? [];

        if ($type === null) {
            return $paths;
        }

        return array_filter($paths, fn ($path) => in_array($path['type'] ?? '', [$type, 'both'], true));
    }

    /**
     * Get the default video extensions to scan for.
     *
     * @return array<string>
     */
    public function getVideoExtensions(): array
    {
        return $this->video_extensions ?? [
            'mp4', 'mkv', 'avi', 'mov', 'wmv', 'flv', 'webm',
            'm4v', 'mpeg', 'mpg', 'ts', 'm2ts', 'mts', 'vob',
        ];
    }

    /**
     * The library settings the Rust worker's local and WebDAV syncs scan with: every
     * configured path (with its name and type), the video extensions and the scan modes.
     *
     * @return array{paths: list<array{path: string, name: ?string, type: string}>, video_extensions: list<string>, scan_recursive: bool, use_torrent_parser: bool}
     */
    public function rustLibraryOptions(): array
    {
        return [
            'paths' => array_values(array_map(fn (array $path): array => [
                'path' => (string) ($path['path'] ?? ''),
                'name' => isset($path['name']) ? (string) $path['name'] : null,
                'type' => (string) ($path['type'] ?? ''),
            ], $this->local_media_paths ?? [])),
            'video_extensions' => array_values(array_map('strval', $this->getVideoExtensions())),
            'scan_recursive' => (bool) $this->scan_recursive,
            'use_torrent_parser' => (bool) $this->use_torrent_parser,
        ];
    }

    /**
     * Get networks associated with this integration.
     */
    public function networks(): HasMany
    {
        return $this->hasMany(Network::class);
    }

    /**
     * Scope to only enabled integrations.
     */
    public function scopeEnabled($query)
    {
        return $query->where('enabled', true);
    }

    /**
     * Scope to integrations eligible for Plex DVR sync.
     */
    public function scopeEligibleForPlexDvr(Builder $query, ?int $integrationId = null)
    {
        $query->where('type', 'plex')
            ->where('enabled', true)
            ->where('plex_management_enabled', true)
            ->whereNotNull('plex_dvr_id')
            ->whereNotNull('plex_dvr_tuners');

        if ($integrationId) {
            $query->where('id', $integrationId);
        }

        return $query;
    }

    /**
     * Get selected library IDs for a specific type (movies or tvshows).
     * Mixed Content libraries hold both, so they count for either type.
     *
     * @param  string  $type  'movies' or 'tvshows'
     * @return array<string>
     */
    public function getSelectedLibraryIdsForType(string $type): array
    {
        if (! $this->hasLibrarySelection()) {
            return [];
        }

        $selectedIds = $this->selected_library_ids;

        return collect($this->available_libraries)
            ->filter(fn ($lib) => in_array($lib['type'] ?? null, [$type, 'mixed'], true) && in_array($lib['id'], $selectedIds))
            ->pluck('id')
            ->values()
            ->toArray();
    }

    /**
     * Whether the user has picked specific libraries to import. Integrations
     * without a selection (created before library selection existed) import
     * every library; with a selection, a content type that has no selected
     * library imports nothing.
     *
     * A selection only counts when at least one selected id is still a known
     * library. Otherwise (libraries recreated on the server, stale cache) the
     * sync would import nothing and its stale cleanup would wipe the playlist.
     */
    public function hasLibrarySelection(): bool
    {
        $selectedIds = $this->selected_library_ids ?? [];

        if (empty($selectedIds) || empty($this->available_libraries)) {
            return false;
        }

        return collect($this->available_libraries)
            ->contains(fn ($library) => in_array($library['id'] ?? null, $selectedIds));
    }

    /**
     * Return null when imports are intentionally unfiltered, or a safe list that excludes
     * libraries generated by managed publishing.
     *
     * @return array<string>|null
     */
    public function getImportLibraryIdsForType(string $type): ?array
    {
        $managedMappings = $this->embyLibraryMappings()
            ->where('collection_type', $type)
            ->where('enabled', true)
            ->where(fn (Builder $query): Builder => $query
                ->whereNotNull('target_library_id')
                ->orWhere('is_managed', true))
            ->select(['id', 'target_library_id'])
            ->cursor();

        $managedLibraryIds = [];
        $requiresFilteredImport = false;
        foreach ($managedMappings as $mapping) {
            $requiresFilteredImport = true;
            if ($mapping->target_library_id !== null) {
                $managedLibraryIds[] = $mapping->target_library_id;
            }
        }

        // With a library selection, only the selected libraries of this type are
        // imported, and none at all when the user picked no library of this type.
        if ($this->hasLibrarySelection()) {
            return array_values(array_diff($this->getSelectedLibraryIdsForType($type), $managedLibraryIds));
        }

        if (! $requiresFilteredImport) {
            return null;
        }

        return collect($this->available_libraries ?? [])
            ->filter(fn (array $library): bool => ($library['type'] ?? null) === $type
                && ! in_array($library['id'] ?? null, $managedLibraryIds, true))
            ->pluck('id')
            ->filter()
            ->values()
            ->all();
    }

    /**
     * Check if any libraries of a specific type are selected.
     *
     * @param  string  $type  'movies' or 'tvshows'
     */
    public function hasSelectedLibrariesOfType(string $type): bool
    {
        return ! empty($this->getSelectedLibraryIdsForType($type));
    }

    /**
     * Get the names of selected libraries for display.
     *
     * @return array<string>
     */
    public function getSelectedLibraryNames(): array
    {
        $selectedIds = $this->selected_library_ids ?? [];
        $availableLibraries = $this->available_libraries ?? [];

        if (empty($selectedIds) || empty($availableLibraries)) {
            return [];
        }

        return collect($availableLibraries)
            ->filter(fn ($lib) => in_array($lib['id'], $selectedIds))
            ->pluck('name')
            ->toArray();
    }

    /**
     * Validate that selected libraries still exist on the media server.
     * Returns missing library IDs.
     *
     * @param  array  $currentLibraries  Libraries fetched from the server
     * @return array<string> IDs of libraries that were selected but no longer exist
     */
    public function validateSelectedLibraries(array $currentLibraries): array
    {
        $selectedIds = $this->selected_library_ids ?? [];
        $currentIds = collect($currentLibraries)->pluck('id')->toArray();

        return array_diff($selectedIds, $currentIds);
    }
}
