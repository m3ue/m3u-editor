<?php

namespace App\Jobs;

use App\Enums\Status;
use App\Facades\ProxyFacade;
use App\Interfaces\MediaServer;
use App\Models\Category;
use App\Models\Channel;
use App\Models\Episode;
use App\Models\Group;
use App\Models\MediaServerIntegration;
use App\Models\Playlist;
use App\Models\Season;
use App\Models\Series;
use App\Services\EmbyJellyfinService;
use App\Services\LocalMediaService;
use App\Services\MediaServerService;
use App\Services\RustWorker;
use App\Services\TmdbService;
use App\Support\ReleaseDate;
use App\Support\TmdbEnrichment;
use Carbon\Carbon;
use Exception;
use Filament\Notifications\Notification;
use Illuminate\Contracts\Queue\ShouldBeUnique;
use Illuminate\Contracts\Queue\ShouldQueue;
use Illuminate\Foundation\Queue\Queueable;
use Illuminate\Support\Collection;
use Illuminate\Support\Facades\Log;
use Illuminate\Support\Str;

/**
 * SyncMediaServer Job - The "Engine" for media server syncs
 *
 * Fetches content from a media server and syncs it into the M3U Editor's
 * standard tables (playlists, groups, channels, categories, series, episodes).
 * Emby and Jellyfin libraries are synced by the Rust worker (`media-server.sync`,
 * finished by App\Jobs\RustWorker\MediaServerSynced) once the connection and the
 * selected libraries check out; Plex, local and WebDAV libraries sync here.
 */
class SyncMediaServer implements ShouldBeUnique, ShouldQueue
{
    use Queueable;

    /**
     * Number of times to retry on failure.
     */
    public int $tries = 1;

    /**
     * Timeout in seconds, from MEDIA_SERVER_SYNC_TIMEOUT (set in the constructor).
     */
    public int $timeout = 7200;

    /**
     * Sync statistics.
     */
    protected array $stats = [
        'movies_synced' => 0,
        'series_synced' => 0,
        'episodes_synced' => 0,
        'groups_created' => 0,
        'categories_created' => 0,
        'movies_removed' => 0,
        'series_removed' => 0,
        'episodes_removed' => 0,
        'seasons_removed' => 0,
        'groups_removed' => 0,
        'categories_removed' => 0,
        'errors' => [],
    ];

    /**
     * Batch number for this sync operation.
     */
    protected string $batchNo;

    /**
     * Set once the integration or its playlist is found deleted mid-sync.
     */
    protected bool $syncTargetDeleted = false;

    /**
     * The number of seconds after which the job's unique lock will be released.
     * Matches the job timeout (set in the constructor).
     */
    public int $uniqueFor = 7200;

    /**
     * Movies and series that failed to sync this run. Their existing records
     * keep the previous batch number, so stale cleanup is skipped for that
     * content type rather than deleting items that are still on the server.
     */
    protected int $failedMovies = 0;

    protected int $failedSeries = 0;

    /**
     * Create a new job instance.
     */
    public function __construct(
        public int $integrationId,
    ) {
        $this->batchNo = Str::orderedUuid()->toString();
        $this->timeout = (int) config('dev.media_server_sync_timeout', 7200);
        $this->uniqueFor = $this->timeout;
    }

    /**
     * Get the unique ID for this job (prevents duplicate syncs for the same integration).
     */
    public function uniqueId(): string
    {
        return 'sync-media-server-'.$this->integrationId;
    }

    /**
     * Execute the job.
     */
    public function handle(): void
    {
        $integration = MediaServerIntegration::find($this->integrationId);

        if (! $integration) {
            Log::error('SyncMediaServer: Integration not found', ['id' => $this->integrationId]);

            return;
        }

        if (! $integration->enabled) {
            Log::info('SyncMediaServer: Integration is disabled', ['id' => $this->integrationId]);

            return;
        }

        Log::info('SyncMediaServer: Starting sync', [
            'integration_id' => $integration->id,
            'name' => $integration->name,
            'type' => $integration->type,
        ]);

        // Set initial status
        $integration->update([
            'status' => 'processing',
            'progress' => 0,
            'movie_progress' => 0,
            'series_progress' => 0,
        ]);

        try {
            // Ensure playlist exists for this integration
            $playlist = $this->ensurePlaylist($integration);

            // Create the service
            $service = MediaServerService::make($integration);

            // Test connection first
            $connectionTest = $service->testConnection();
            if (! $connectionTest['success']) {
                throw new Exception('Connection failed: '.$connectionTest['message']);
            }

            // AIOStreams is on-demand only — no content to sync after connection is verified.
            if ($integration->isAioStreams()) {
                $integration->update([
                    'status' => 'completed',
                    'progress' => 100,
                    'movie_progress' => 100,
                    'series_progress' => 100,
                    'last_synced_at' => now(),
                    'aiostreams_catalogs' => $integration->aiostreams_catalogs,
                    'aiostreams_logo' => $integration->aiostreams_logo,
                    'aiostreams_selected_catalog_ids' => $integration->aiostreams_selected_catalog_ids,
                    'aiostreams_meta_id_prefixes' => $integration->aiostreams_meta_id_prefixes,
                ]);

                $playlist->update([
                    'status' => Status::Completed,
                    'processing' => [],
                    'synced' => now(),
                ]);

                Notification::make()
                    ->success()
                    ->title(__('AIOStreams Connected'))
                    ->body($connectionTest['message'] ?? "Connected to {$integration->name}.")
                    ->broadcast($integration->user)
                    ->sendToDatabase($integration->user);

                return;
            }

            // Validate selected libraries still exist
            $this->validateSelectedLibraries($integration, $service);

            $integration->update(['progress' => 10]);

            // Emby/Jellyfin: the Rust worker syncs the library from here;
            // App\Jobs\RustWorker\MediaServerSynced finishes the sync
            if ($service instanceof EmbyJellyfinService) {
                app(RustWorker::class)->push('media-server.sync', [
                    'options' => $this->rustOptions($integration, $playlist, $service),
                    'timezone' => date_default_timezone_get(),
                    'context' => ['integration_id' => $integration->id, 'playlist_id' => $playlist->id],
                ]);

                return;
            }

            // Sync movies (as VOD channels)
            if ($integration->import_movies) {
                $this->syncMovies($integration, $playlist, $service);
                if ($this->syncTargetDeleted) {
                    $this->logSyncTargetDeleted($integration);

                    return;
                }
                $integration->update(['progress' => 50]);
            }

            // Sync series and episodes
            if ($integration->import_series) {
                $this->syncSeries($integration, $playlist, $service);
                if ($this->syncTargetDeleted) {
                    $this->logSyncTargetDeleted($integration);

                    return;
                }
            }

            // Remove stale records no longer present on the media server
            $this->cleanupStaleRecords($integration, $playlist);

            $this->completed($integration, $playlist, $service);
        } catch (\Throwable $e) {
            if (isset($playlist) && $this->syncTargetWasDeleted($playlist)) {
                $this->logSyncTargetDeleted($integration);

                return;
            }

            $this->stats['errors'][] = $e->getMessage();
            $this->syncFailed($integration, $playlist ?? null, $e->getMessage(), $e->getTraceAsString());
        }
    }

    /**
     * The finished sync (also run by App\Jobs\RustWorker\MediaServerSynced): the statuses, the
     * owner's notification and the follow-up matching and metadata jobs.
     */
    protected function completed(MediaServerIntegration $integration, Playlist $playlist, MediaServer $service): void
    {
        // Update integration with sync stats
        $integration->update([
            'status' => 'completed',
            'progress' => 100,
            'movie_progress' => 100,
            'series_progress' => 100,
            'last_synced_at' => now(),
            'sync_stats' => $this->sanitizeForJson($this->stats),
        ]);

        // Update playlist status
        $playlist->update([
            'status' => Status::Completed,
            'processing' => [],
            'synced' => now(),
        ]);

        // Send success notification
        $body = "Synced {$this->stats['movies_synced']} movies and {$this->stats['series_synced']} series from {$integration->name}";

        if ($integration->usesLocalPathConfig() && $this->stats['series_synced'] === 0 && $service instanceof LocalMediaService) {
            $flatWarnings = $service->getSeriesPathWarnings();

            if (! empty($flatWarnings)) {
                $body .= '. Warning: '.implode(' ', $flatWarnings);
            }
        }

        Notification::make()
            ->success()
            ->title('Media Server Sync Complete')
            ->body($body)
            ->broadcast($integration->user)
            ->sendToDatabase($integration->user);

        Log::info('SyncMediaServer: Sync completed', [
            'integration_id' => $integration->id,
            'stats' => $this->stats,
        ]);

        // Re-match provider playlists that prefer media server sources
        // (Emby/Jellyfin/Plex only; local ids arrive later via FetchTmdbIds,
        // which carries the matching job as postCompletionJobs).
        if (! $integration->usesLocalPathConfig()) {
            $this->dispatchSourceMatching($integration);
        }

        // Dispatch TMDB metadata lookup for local media integrations
        $this->dispatchMetadataLookup($integration, $playlist);
    }

    /**
     * A failed sync (also run by App\Jobs\RustWorker\MediaServerSynced): the statuses with the
     * errors so far, and the owner's notification.
     */
    protected function syncFailed(MediaServerIntegration $integration, ?Playlist $playlist, string $message, ?string $trace = null): void
    {
        $integration->update([
            'status' => 'failed',
            'sync_stats' => $this->sanitizeForJson($this->stats),
        ]);

        $playlist?->update([
            'status' => Status::Failed,
            'processing' => [],
            'errors' => $message,
        ]);

        Notification::make()
            ->danger()
            ->title('Media Server Sync Failed')
            ->body("Failed to sync {$integration->name}: {$message}")
            ->broadcast($integration->user)
            ->sendToDatabase($integration->user);

        Log::error('SyncMediaServer: Sync failed', [
            'integration_id' => $integration->id,
            'error' => $message,
            'trace' => $trace,
        ]);
    }

    /**
     * Finish a sync the Rust worker ran (App\Jobs\RustWorker\MediaServerSynced).
     *
     * @param  array{stats: array<string, mixed>, target_deleted: bool, error: ?string, enabled_changed: bool}  $outcome
     */
    public static function finishFromRust(int $integrationId, int $playlistId, array $outcome): void
    {
        $job = new self($integrationId);
        $job->stats = $outcome['stats'];

        // ChannelObserver::updated() on the channels the sync re-enabled (debounced by the job)
        if ($outcome['enabled_changed']) {
            SyncPlexDvrJob::dispatchIfConfigured(trigger: 'channel_observer');
        }

        $integration = MediaServerIntegration::find($integrationId);
        $playlist = Playlist::find($playlistId);
        if ($outcome['target_deleted'] || ! $integration || ! $playlist) {
            Log::info('SyncMediaServer: Integration or playlist deleted during sync, stopping', [
                'integration_id' => $integrationId,
                'name' => $integration?->name,
            ]);

            return;
        }

        if ($outcome['error'] !== null) {
            $job->syncFailed($integration, $playlist, $outcome['error']);

            return;
        }

        $job->completed($integration, $playlist, MediaServerService::make($integration));
    }

    /**
     * What the Rust worker syncs with: the integration's settings and the client's connection.
     *
     * @return array<string, mixed>
     */
    protected function rustOptions(MediaServerIntegration $integration, Playlist $playlist, EmbyJellyfinService $service): array
    {
        return [
            'integration_id' => $integration->id,
            'kind' => $integration->type,
            'playlist_id' => $playlist->id,
            'playlist_user_id' => $playlist->user_id,
            ...$service->rustClientOptions(),
            'genre_handling' => $integration->genre_handling,
            'import_movies' => (bool) $integration->import_movies,
            'import_series' => (bool) $integration->import_series,
            'movie_library_ids' => $integration->getImportLibraryIdsForType('movies'),
            'series_library_ids' => $integration->getImportLibraryIdsForType('tvshows'),
            'uses_local_path_config' => $integration->usesLocalPathConfig(),
            'batch_no' => $this->batchNo,
            'proxy_base_url' => ProxyFacade::getBaseUrl(),
            'url_version' => (int) config('proxy.media_server_url_version', 1),
            'stats' => $this->stats,
        ];
    }

    /**
     * Whether the integration or its playlist was deleted while this sync was
     * running. Deleting an integration also deletes its playlist, so without
     * this check every remaining item fails a foreign key insert.
     */
    protected function syncTargetWasDeleted(Playlist $playlist): bool
    {
        if (! $this->syncTargetDeleted) {
            $this->syncTargetDeleted = ! Playlist::query()->whereKey($playlist->id)->exists()
                || ! MediaServerIntegration::query()->whereKey($this->integrationId)->exists();
        }

        return $this->syncTargetDeleted;
    }

    protected function logSyncTargetDeleted(MediaServerIntegration $integration): void
    {
        Log::info('SyncMediaServer: Integration or playlist deleted during sync, stopping', [
            'integration_id' => $integration->id,
            'name' => $integration->name,
        ]);
    }

    /**
     * Ensure a playlist exists for this integration.
     */
    protected function ensurePlaylist(MediaServerIntegration $integration): Playlist
    {
        return $integration->getOrCreatePlaylist();
    }

    /**
     * Sync movies from the media server as VOD channels.
     */
    protected function syncMovies(
        MediaServerIntegration $integration,
        Playlist $playlist,
        MediaServer $service
    ): void {
        // Show that scanning has started (scan phase: 0→40%)
        $integration->update(['movie_progress' => 5]);

        // Hook into WebDAV's scan phase to show incremental progress while directories are scanned.
        if (method_exists($service, 'setScanProgressCallback')) {
            $scanCount = 0;
            $service->setScanProgressCallback(function (int $found) use ($integration, &$scanCount): void {
                // Throttle: update DB only every 10 items to avoid excessive writes during scanning.
                if ($found - $scanCount >= 10) {
                    $scanCount = $found;
                    // Scan phase reports 5–40%; capped so we never overshoot into sync territory.
                    $scanProgress = min(40, 5 + (int) ($found / 2));
                    $integration->update(['movie_progress' => $scanProgress]);
                }
            });
        }

        $movies = $service->fetchMovies();

        Log::info('SyncMediaServer: Fetched movies', [
            'integration_id' => $integration->id,
            'count' => $movies->count(),
        ]);

        $totalMovies = $movies->count();
        $integration->update([
            'total_movies' => $totalMovies,
            'movie_progress' => 40, // scan complete; sync phase starts at 40%
        ]);

        foreach ($movies as $index => $movie) {
            if ($this->syncTargetWasDeleted($playlist)) {
                return;
            }

            try {
                $this->syncMovie($integration, $playlist, $service, $movie);
                $this->stats['movies_synced']++;

                // Update after every movie (sync phase: 40→100%).
                // DB writes are cheap; frequent updates give smooth progress.
                $syncFraction = $totalMovies > 0 ? ($index + 1) / $totalMovies : 1;
                $integration->update(['movie_progress' => 40 + (int) ($syncFraction * 60)]);
            } catch (Exception $e) {
                $this->failedMovies++;
                $this->stats['errors'][] = "Movie '{$movie['Name']}': {$e->getMessage()}";
                Log::warning('SyncMediaServer: Failed to sync movie', [
                    'movie' => $movie['Name'] ?? 'Unknown',
                    'error' => $e->getMessage(),
                ]);
            }
        }
    }

    /**
     * Build the rich cast_list wire shape ({id, name, character, photo}) from a
     * media server People array.
     *
     * Emby/Jellyfin/Plex only expose their own internal person ids, never a
     * TMDB person id, so `id` is always null here. The m3u-tv client treats
     * cast_list as display-only (photo / name / character) and tolerates a
     * null id, so this stays useful without a resolvable id.
     *
     * @param  array<int, array<string, mixed>>  $people
     * @return array<int, array{id: null, name: string, character: string, photo: ?string}>
     */
    protected function buildCastList(array $people, MediaServer $service): array
    {
        return collect($people)
            ->filter(fn ($p) => ($p['Type'] ?? '') === 'Actor' && ! empty($p['Name']))
            ->take(15)
            ->map(function ($p) use ($service) {
                $photo = null;
                if (! empty($p['PrimaryImageUrl'])) {
                    $photo = $p['PrimaryImageUrl'];
                } elseif (! empty($p['Id']) && ! empty($p['PrimaryImageTag'])) {
                    $photo = $service->getImageUrl((string) $p['Id'], 'Primary');
                }

                return [
                    'id' => null,
                    'name' => $p['Name'],
                    'character' => $p['Role'] ?? '',
                    'photo' => $photo,
                ];
            })
            ->values()
            ->all();
    }

    /**
     * Resolve a transparent title logo (clearlogo) for a media server item.
     *
     * Only Emby/Jellyfin expose a distinct Logo image; Plex has no clearlogo
     * equivalent and never sets ImageTags['Logo'], so this returns null there.
     *
     * @param  array<string, mixed>  $item
     */
    protected function resolveClearLogo(array $item, string $itemId, MediaServer $service): ?string
    {
        if (empty($item['ImageTags']['Logo'])) {
            return null;
        }

        return $service->getImageUrl($itemId, 'Logo');
    }

    /**
     * Build the studios/networks wire shape ({id, name, logo}) TMDB enrichment uses,
     * from a media server Studios array. Like cast_list, `id` is always null (media
     * servers only expose internal ids), and there is no logo.
     *
     * @param  array<int, array<string, mixed>>  $studios
     * @return list<array{id: null, name: string, logo: null}>
     */
    protected function buildStudioList(array $studios): array
    {
        return collect($studios)
            ->filter(fn ($studio) => ! empty($studio['Name']))
            ->map(fn ($studio) => [
                'id' => null,
                'name' => $studio['Name'],
                'logo' => null,
            ])
            ->values()
            ->all();
    }

    /**
     * Sync a single movie as a VOD channel.
     */
    protected function syncMovie(
        MediaServerIntegration $integration,
        Playlist $playlist,
        MediaServer $service,
        array $movie
    ): void {
        $itemId = $movie['Id'];
        $genres = $service->extractGenres($movie);
        $container = $service->getContainerExtension($movie);

        // Ensure group exists for the first genre (or all if genre_handling='all')
        $group = $this->ensureGroup($playlist, $genres[0]);

        // Build the direct stream URL
        $streamUrl = $service->getStreamUrl($itemId, $container);
        $imageUrl = $service->getImageUrl($itemId, 'Primary');
        $backdropUrl = $service->getImageUrl($itemId, 'Backdrop');

        // Extract runtime in minutes and convert to formatted duration
        $runtimeTicks = $movie['RunTimeTicks'] ?? 0;
        $runtimeSeconds = $service->ticksToSeconds($runtimeTicks) ?? 0;
        $runtimeMinutes = $runtimeSeconds > 0 ? (int) ($runtimeSeconds / 60) : null;
        $duration = $runtimeSeconds > 0 ? gmdate('H:i:s', $runtimeSeconds) : null;

        // Extract external IDs (Tmdb/Tvdb/Imdb keys, same as syncEpisode reads)
        $providerIds = $movie['ProviderIds'] ?? [];
        $movieTmdbId = isset($providerIds['Tmdb']) && $providerIds['Tmdb'] !== '' ? (int) $providerIds['Tmdb'] : null;
        $movieTvdbId = isset($providerIds['Tvdb']) && $providerIds['Tvdb'] !== '' ? (int) $providerIds['Tvdb'] : null;
        $movieImdbId = isset($providerIds['Imdb']) && $providerIds['Imdb'] !== '' ? $providerIds['Imdb'] : null;

        // Extract director(s) from People array
        $directors = array_column(
            array_filter($movie['People'] ?? [], fn ($p) => ($p['Type'] ?? '') === 'Director'),
            'Name'
        );

        // Extract actors from People array (limit to 10)
        $actors = array_slice(array_column(
            array_filter($movie['People'] ?? [], fn ($p) => ($p['Type'] ?? '') === 'Actor'),
            'Name'
        ), 0, 10);

        // Rich cast list (id null - media servers only expose internal person ids) + clearlogo
        $castList = $this->buildCastList($movie['People'] ?? [], $service);
        $clearLogo = $this->resolveClearLogo($movie, $itemId, $service);
        $studios = $this->buildStudioList($movie['Studios'] ?? []);

        // Handle ProductionLocations - might be array or string
        $locations = $movie['ProductionLocations'] ?? [];
        $country = is_array($locations) ? implode(', ', $locations) : (string) $locations;

        // Build info structure compatible with Xtream API output
        $syncInfo = [
            'media_server_id' => $itemId,
            'media_server_type' => $integration->type,
            'name' => $movie['Name'],
            'o_name' => $movie['OriginalTitle'] ?? $movie['Name'],
            'cover_big' => $imageUrl,
            'movie_image' => $imageUrl,
            'release_date' => ReleaseDate::normalize($movie['PremiereDate'] ?? null),
            'plot' => $movie['Overview'] ?? '',
            'description' => $movie['Overview'] ?? '',
            'director' => implode(', ', $directors),
            'actors' => implode(', ', $actors),
            'cast' => implode(', ', $actors),
            'genre' => implode(', ', $genres),
            'duration_secs' => $runtimeSeconds ?: null,
            'duration' => $duration,
            'episode_run_time' => $runtimeMinutes,
            'backdrop_path' => $backdropUrl ? [$backdropUrl] : [],
            'youtube_trailer' => null,
            'country' => $country,
            // Provider-owned, like an Xtream provider's mpaa_rating: TMDB's certification
            // stays in tmdb_certification as the fallback.
            'mpaa_rating' => $movie['OfficialRating'] ?? null,
        ];

        if (! empty($castList)) {
            $syncInfo['cast_list'] = $castList;
        }
        if (! empty($clearLogo)) {
            $syncInfo['clearlogo'] = $clearLogo;
        }
        if (! empty($studios)) {
            $syncInfo['studios'] = $studios;
        }

        // Find or create the channel
        $sourceId = "media-server-{$integration->id}-{$itemId}";
        $channel = Channel::firstOrNew([
            'playlist_id' => $playlist->id,
            'source_id' => $sourceId,
        ]);

        $isNew = ! $channel->exists;

        // For existing channels, merge info to preserve TMDB-populated fields (plot, cover, etc.)
        // Sync data only overwrites fields that have non-empty values from the media server
        if ($isNew) {
            $info = $syncInfo;
        } else {
            $existingInfo = $channel->info ?? [];
            $info = $existingInfo;

            // Fields that should be preserved when TMDB has enriched them
            $tmdbProtectedKeys = ['genre'];

            // Only overwrite fields from sync if they have meaningful (non-empty) values
            foreach ($syncInfo as $key => $value) {
                // Skip TMDB-protected fields on existing channels that have been enriched
                if (in_array($key, $tmdbProtectedKeys) && $channel->last_metadata_fetch !== null && isset($existingInfo[$key]) && $existingInfo[$key] !== $value) {
                    continue;
                }

                if ($value !== '' && $value !== null && $value !== []) {
                    $info[$key] = $value;
                } elseif (! isset($info[$key])) {
                    // Set the key if it doesn't exist at all (even if value is empty)
                    $info[$key] = $value;
                }
            }

            // A TMDB-checked channel keeps the fields TMDB owns (clearlogo, cast_list,
            // backdrop, etc.) so a TMDB fetch isn't rolled back by the next sync;
            // TMDB-only keys are carried over by the merge above.
            $info = TmdbEnrichment::preserveOnProviderRefresh(
                $existingInfo,
                $info,
                TmdbEnrichment::isTmdbChecked($existingInfo) ? TmdbEnrichment::MEDIA_SERVER_PREFERRED_VOD_INFO_KEYS : [],
            );
        }

        // For existing channels that have been TMDB-enriched, preserve the TMDB group/genre
        // instead of overwriting with the library folder name (e.g., "Movies")
        $hasTmdbGroup = ! $isNew && $channel->last_metadata_fetch !== null
            && ! empty($channel->group) && $channel->group !== $group->name;

        $channel->fill([
            'name' => $movie['Name'],
            'title' => $movie['Name'],
            'url' => $streamUrl,
            'logo' => ($isNew || ! empty($imageUrl)) ? $imageUrl : $channel->logo,
            'logo_internal' => ($isNew || ! empty($imageUrl)) ? $imageUrl : $channel->logo_internal,
            'group' => $hasTmdbGroup ? $channel->group : $group->name,
            'group_internal' => $hasTmdbGroup ? $channel->group_internal : $group->name,
            'group_id' => $hasTmdbGroup ? $channel->group_id : $group->id,
            'user_id' => $playlist->user_id,
            'enabled' => true,
            'is_vod' => true,
            'container_extension' => $container,
            'import_batch_no' => $this->batchNo,
            'year' => $movie['ProductionYear'] ?? null,
            'rating' => $movie['CommunityRating'] ?? null,
            // Never overwrite an existing id with null (local items get ids later from FetchTmdbIds)
            'tmdb_id' => $movieTmdbId ?: ($isNew ? null : $channel->tmdb_id),
            'tvdb_id' => $movieTvdbId ?: ($isNew ? null : $channel->tvdb_id),
            'imdb_id' => $movieImdbId ?: ($isNew ? null : $channel->imdb_id),
            'source_added_at' => $this->parseDateCreated($movie['DateCreated'] ?? null) ?? ($isNew ? null : $channel->source_added_at),
            'info' => $info,
        ]);

        // Only reset last_metadata_fetch for new local-style media channels (existing ones keep their timestamp)
        // For non-local-style (Emby/Jellyfin/Plex), set to now() so FetchTmdbIds skips them (they already have metadata)
        if ($isNew && $integration->usesLocalPathConfig()) {
            $channel->last_metadata_fetch = null;
        } elseif (! $integration->usesLocalPathConfig()) {
            $channel->last_metadata_fetch = now();
        }

        $channel->save();
    }

    /**
     * Parse a media server DateCreated value, ignoring the .NET
     * "0001-01-01" placeholder Emby/Jellyfin return for unknown dates.
     */
    protected function parseDateCreated(mixed $value): ?Carbon
    {
        if (! is_string($value) || $value === '') {
            return null;
        }

        try {
            $date = Carbon::parse($value);
        } catch (Exception) {
            return null;
        }

        return $date->year > 1970 ? $date->setTimezone(config('app.timezone')) : null;
    }

    /**
     * Ensure a group exists for the given genre.
     */
    protected function ensureGroup(Playlist $playlist, string $genreName): Group
    {
        $group = Group::withTrashed()
            ->where('playlist_id', $playlist->id)
            ->where('name', $genreName)
            ->first();

        if (! $group) {
            $group = Group::create([
                'name' => $genreName,
                'name_internal' => $genreName,
                'user_id' => $playlist->user_id,
                'playlist_id' => $playlist->id,
                'type' => 'vod',
                'import_batch_no' => $this->batchNo,
            ]);
            $this->stats['groups_created']++;
        } else {
            if ($group->trashed()) {
                $group->restore();
            }
            $group->update(['import_batch_no' => $this->batchNo]);
        }

        return $group;
    }

    /**
     * Sync series from the media server.
     */
    protected function syncSeries(
        MediaServerIntegration $integration,
        Playlist $playlist,
        MediaServer $service
    ): void {
        // Show that series scanning has started (scan phase: 0→40%)
        $integration->update(['series_progress' => 5]);

        if (method_exists($service, 'setScanProgressCallback')) {
            $scanCount = 0;
            $service->setScanProgressCallback(function (int $found) use ($integration, &$scanCount): void {
                if ($found - $scanCount >= 5) {
                    $scanCount = $found;
                    $scanProgress = min(40, 5 + (int) ($found / 2));
                    $integration->update(['series_progress' => $scanProgress]);
                }
            });
        }

        $seriesList = $service->fetchSeries();

        Log::info('SyncMediaServer: Fetched series', [
            'integration_id' => $integration->id,
            'count' => $seriesList->count(),
        ]);

        $totalSeries = $seriesList->count();
        $integration->update([
            'total_series' => $totalSeries,
            'series_progress' => 40, // scan complete; sync phase starts at 40%
        ]);

        foreach ($seriesList as $index => $seriesData) {
            if ($this->syncTargetWasDeleted($playlist)) {
                return;
            }

            // Optimistic progress update BEFORE processing — syncOneSeries() involves
            // multiple slow WebDAV requests, so advance the bar at start, not end.
            $syncFraction = $totalSeries > 0 ? $index / $totalSeries : 0;
            $integration->update(['series_progress' => 40 + (int) ($syncFraction * 60)]);

            try {
                $this->syncOneSeries($integration, $playlist, $service, $seriesData);
                $this->stats['series_synced']++;
            } catch (Exception $e) {
                $this->failedSeries++;
                $this->stats['errors'][] = "Series '{$seriesData['Name']}': {$e->getMessage()}";
                Log::warning('SyncMediaServer: Failed to sync series', [
                    'series' => $seriesData['Name'] ?? 'Unknown',
                    'error' => $e->getMessage(),
                ]);
            }
        }

        $integration->update(['series_progress' => 100]);
    }

    /**
     * Sync a single series with its seasons and episodes.
     */
    protected function syncOneSeries(
        MediaServerIntegration $integration,
        Playlist $playlist,
        MediaServer $service,
        array $seriesData
    ): void {
        $seriesId = $seriesData['Id'];

        // Fetch detailed series info for cast, directors, and external IDs
        $detailedData = $service->fetchSeriesDetails($seriesId);
        if ($detailedData) {
            $seriesData = array_merge($seriesData, $detailedData);
        }

        $genres = $service->extractGenres($seriesData);
        if (empty($genres)) {
            $genres = ['Uncategorized'];
        }

        // Ensure category exists for the first genre
        $category = $this->ensureCategory($playlist, $genres[0]);

        // Extract cast and directors
        $people = $seriesData['People'] ?? [];
        $actors = array_slice(array_column(
            array_filter($people, fn ($p) => ($p['Type'] ?? '') === 'Actor'),
            'Name'
        ), 0, 10);
        $directors = $seriesData['Directors'] ?? array_column(
            array_filter($people, fn ($p) => ($p['Type'] ?? '') === 'Director'),
            'Name'
        );

        // Rich cast list (id null - media servers only expose internal person ids) + clearlogo
        $castList = $this->buildCastList($people, $service);
        $clearLogo = $this->resolveClearLogo($seriesData, $seriesId, $service);

        // Extract external IDs (Plex uses ProviderIds, Emby uses ProviderIds directly)
        $providerIds = $seriesData['ProviderIds'] ?? [];
        $tmdbId = $providerIds['Tmdb'] ?? $providerIds['Tmdb'] ?? null;
        $tvdbId = $providerIds['Tvdb'] ?? $providerIds['Tvdb'] ?? null;
        $imdbId = $providerIds['Imdb'] ?? $providerIds['Imdb'] ?? null;

        // Extract backdrop paths
        $backdropPaths = $seriesData['BackdropImageTags'] ?? [];
        if (! empty($backdropPaths)) {
            // Convert to full URLs if they're just paths
            $backdropPaths = array_map(function ($path) use ($service, $seriesId) {
                if (str_starts_with($path, '/') || str_starts_with($path, 'http')) {
                    return $service->getImageUrl($seriesId, 'Backdrop');
                }

                return $service->getImageUrl($seriesId, 'Backdrop');
            }, is_array($backdropPaths) ? $backdropPaths : [$backdropPaths]);
        }

        // Calculate rating on 5-based scale
        $communityRating = $seriesData['CommunityRating'] ?? null;
        $rating5Based = $communityRating ? round($communityRating / 2, 1) : null;

        // Find or create the series
        $series = Series::firstOrNew([
            'playlist_id' => $playlist->id,
            'source_series_id' => crc32("media-server-{$integration->id}-{$seriesId}"),
        ]);

        $isNewSeries = ! $series->exists;

        // For local media, Overview/People/ProviderIds are empty — don't overwrite
        // TMDB-populated data with empty sync values on existing records
        $syncPlot = $seriesData['Overview'] ?? null;
        $syncCover = $service->getImageUrl($seriesId, 'Primary');
        $syncCast = ! empty($actors) ? implode(', ', $actors) : null;
        $syncDirector = ! empty($directors) ? implode(', ', $directors) : null;

        $seriesMetadata = [
            'media_server_id' => $seriesId,
            'media_server_type' => $integration->type,
            'official_rating' => $seriesData['OfficialRating'] ?? null,
            'original_title' => $seriesData['OriginalTitle'] ?? null,
        ];
        if (! empty($castList)) {
            $seriesMetadata['cast_list'] = $castList;
        }
        if (! empty($clearLogo)) {
            $seriesMetadata['clearlogo'] = $clearLogo;
        }
        $networks = $this->buildStudioList($seriesData['Studios'] ?? []);
        if (! empty($networks)) {
            $seriesMetadata['networks'] = $networks;
        }

        // Keep prior TMDB enrichment this sync pass would otherwise wipe: related_tmdb /
        // vote_count always, cast_list / clearlogo / networks when the server sent none (local
        // libraries return no People / Logo), and on a TMDB-checked series every
        // TMDB-owned field, so a TMDB fetch isn't rolled back by the next sync.
        $isTmdbChecked = TmdbEnrichment::isTmdbChecked($series->metadata);
        $seriesMetadata = TmdbEnrichment::preserveOnProviderRefresh(
            $series->metadata,
            $seriesMetadata,
            $isTmdbChecked
                ? TmdbEnrichment::MEDIA_SERVER_PREFERRED_SERIES_METADATA_KEYS
                : TmdbEnrichment::PREFERRED_SERIES_METADATA_KEYS,
        );

        // For existing series that have been TMDB-enriched, preserve the TMDB genre/category
        // instead of overwriting with the library folder name (e.g., "tv")
        $hasTmdbGenre = ! $isNewSeries && $series->last_metadata_fetch !== null
            && ! empty($series->genre) && $series->genre !== implode(', ', $genres);

        $attributes = [
            'name' => $seriesData['Name'],
            'user_id' => $playlist->user_id,
            'category_id' => $hasTmdbGenre ? $series->category_id : $category->id,
            'source_category_id' => $hasTmdbGenre
                ? ($series->source_category_id ?? $series->category_id)
                : ($category->source_category_id ?? $category->id),
            'import_batch_no' => $this->batchNo,
            'enabled' => true,
            'cover' => ($isNewSeries || ! empty($syncCover)) ? $syncCover : $series->cover,
            'plot' => ($isNewSeries || ! empty($syncPlot)) ? $syncPlot : $series->plot,
            'genre' => $hasTmdbGenre ? $series->genre : implode(', ', $genres),
            'release_date' => ReleaseDate::normalize($seriesData['PremiereDate'] ?? null) ?? $seriesData['ProductionYear'] ?? null,
            'cast' => ($isNewSeries || ! empty($syncCast)) ? $syncCast : $series->cast,
            'director' => ($isNewSeries || ! empty($syncDirector)) ? $syncDirector : $series->director,
            'rating' => $communityRating,
            'rating_5based' => $rating5Based,
            'backdrop_path' => ! empty($backdropPaths) ? $backdropPaths : ($isNewSeries ? null : $series->backdrop_path),
            'tmdb_id' => $tmdbId ?: ($isNewSeries ? null : $series->tmdb_id),
            'tvdb_id' => $tvdbId ?: ($isNewSeries ? null : $series->tvdb_id),
            'imdb_id' => $imdbId ?: ($isNewSeries ? null : $series->imdb_id),
            'metadata' => $seriesMetadata,
        ];

        // TMDB-owned columns on a TMDB-checked series keep their TMDB value.
        if ($isTmdbChecked) {
            foreach (TmdbEnrichment::MEDIA_SERVER_PREFERRED_SERIES_COLUMNS as $column) {
                if (! blank($series->{$column})) {
                    unset($attributes[$column]);
                }
            }
        }

        $series->fill($attributes);

        // Only reset last_metadata_fetch for new local-style media series (existing ones keep their timestamp)
        // For non-local-style (Emby/Jellyfin/Plex), set to now() so FetchTmdbIds skips them (they already have metadata)
        if ($isNewSeries && $integration->usesLocalPathConfig()) {
            $series->last_metadata_fetch = null;
        } elseif ($isNewSeries || ! $integration->usesLocalPathConfig()) {
            $series->last_metadata_fetch = now();
        }

        $series->save();

        // Fetch and sync seasons
        $seasons = $service->fetchSeasons($seriesId);
        foreach ($seasons as $seasonData) {
            $this->syncSeason($integration, $playlist, $service, $series, $seasonData);
        }
    }

    /**
     * Sync a season and its episodes.
     */
    protected function syncSeason(
        MediaServerIntegration $integration,
        Playlist $playlist,
        MediaServer $service,
        Series $series,
        array $seasonData
    ): void {
        $seasonId = $seasonData['Id'];
        $seasonNumber = $seasonData['IndexNumber'] ?? 1;

        // Create or update the season
        $season = Season::updateOrCreate(
            [
                'series_id' => $series->id,
                'season_number' => $seasonNumber,
            ],
            [
                'name' => $seasonData['Name'] ?? "Season {$seasonNumber}",
                'user_id' => $playlist->user_id,
                'playlist_id' => $playlist->id,
                'cover' => $service->getImageUrl($seasonId, 'Primary'),
                'import_batch_no' => $this->batchNo,
                'metadata' => [
                    'media_server_id' => $seasonId,
                    'media_server_type' => $integration->type,
                    'overview' => $seasonData['Overview'] ?? null,
                ],
            ]
        );

        // Fetch and sync episodes for this season
        $episodes = $service->fetchEpisodes($series->metadata['media_server_id'], $seasonId);
        foreach ($episodes as $episodeData) {
            $this->syncEpisode($integration, $playlist, $service, $series, $season, $episodeData);
            $this->stats['episodes_synced']++;
        }
    }

    /**
     * Sync a single episode.
     */
    protected function syncEpisode(
        MediaServerIntegration $integration,
        Playlist $playlist,
        MediaServer $service,
        Series $series,
        Season $season,
        array $episodeData
    ): void {
        $episodeId = $episodeData['Id'];
        $container = $service->getContainerExtension($episodeData);
        $streamUrl = $service->getStreamUrl($episodeId, $container);
        $imageUrl = $service->getImageUrl($episodeId, 'Primary');
        $runtimeSeconds = $service->ticksToSeconds($episodeData['RunTimeTicks'] ?? 0);

        // Extract bitrate from media sources
        $bitrate = $episodeData['Bitrate'] ?? null;
        if (! $bitrate && ! empty($episodeData['MediaSources'][0]['Bitrate'])) {
            $bitrate = (int) $episodeData['MediaSources'][0]['Bitrate'];
        }

        // Extract external IDs
        $providerIds = $episodeData['ProviderIds'] ?? [];
        $tmdbId = (int) ($providerIds['Tmdb'] ?? 0) ?: null;
        $tvdbId = $providerIds['Tvdb'] ?? null;
        $imdbId = $providerIds['Imdb'] ?? null;

        // Extract rating
        $rating = $episodeData['CommunityRating'] ?? null;

        // Unix timestamp string, the same format Xtream providers send
        $addedAt = $this->parseDateCreated($episodeData['DateCreated'] ?? null);

        $episode = Episode::firstOrNew([
            'playlist_id' => $playlist->id,
            'series_id' => $series->id,
            'source_episode_id' => crc32("media-server-{$integration->id}-{$episodeId}"),
        ]);

        $episode->fill(TmdbEnrichment::preserveEpisodeOnMediaServerSync($episode, [
            'title' => $episodeData['Name'] ?? 'Episode '.($episodeData['IndexNumber'] ?? '?'),
            'user_id' => $playlist->user_id,
            'series_id' => $series->id,
            'season_id' => $season->id,
            'episode_num' => $episodeData['IndexNumber'] ?? null,
            'season' => $season->season_number,
            'url' => $streamUrl,
            'container_extension' => $container,
            'import_batch_no' => $this->batchNo,
            'enabled' => true,
            'plot' => $episodeData['Overview'] ?? null,
            'cover' => $imageUrl,
            // Never wipe a known date when the server stops sending one
            ...($addedAt ? ['added' => (string) $addedAt->timestamp] : []),
            'info' => [
                'media_server_id' => $episodeId,
                'media_server_type' => $integration->type,
                'duration_secs' => $runtimeSeconds ?: null,
                'duration' => $runtimeSeconds > 0 ? gmdate('H:i:s', $runtimeSeconds) : null,
                'movie_image' => $imageUrl,
                'cover_big' => $imageUrl,
                'release_date' => ReleaseDate::normalize($episodeData['PremiereDate'] ?? null),
                'rating' => $rating,
                'bitrate' => $bitrate,
                'season' => $season->season_number,
                // The server's id lives in info only: a null tmdb_id column is what tells
                // FetchTmdbIds an episode still needs its TMDB lookup. Once TMDB has
                // matched the episode, its id wins over the server's.
                'tmdb_id' => $episode->tmdb_id ?? $tmdbId,
                'tvdb_id' => $tvdbId,
                'imdb_id' => $imdbId,
                'official_rating' => $episodeData['OfficialRating'] ?? null,
            ],
        ]))->save();
    }

    /**
     * Ensure a category exists for the given genre.
     */
    protected function ensureCategory(Playlist $playlist, string $genreName): Category
    {
        $category = Category::where('playlist_id', $playlist->id)
            ->where('name', $genreName)
            ->first();

        if (! $category) {
            $category = Category::create([
                'name' => $genreName,
                'name_internal' => $genreName,
                'user_id' => $playlist->user_id,
                'playlist_id' => $playlist->id,
                'import_batch_no' => $this->batchNo,
            ]);
            $this->stats['categories_created']++;
        } else {
            $category->update(['import_batch_no' => $this->batchNo]);
        }

        return $category;
    }

    /**
     * Log when stale cleanup is skipped because some items failed to sync.
     */
    protected function logSkippedCleanup(MediaServerIntegration $integration): void
    {
        if ($this->failedMovies === 0 && $this->failedSeries === 0) {
            return;
        }

        Log::warning('SyncMediaServer: Skipping stale cleanup for content that failed to sync', [
            'integration_id' => $integration->id,
            'failed_movies' => $this->failedMovies,
            'failed_series' => $this->failedSeries,
        ]);
    }

    /**
     * Remove stale records that were not touched during this sync.
     *
     * Any record with an import_batch_no different from the current batch
     * was not present on the media server and should be removed.
     */
    protected function cleanupStaleRecords(
        MediaServerIntegration $integration,
        Playlist $playlist
    ): void {
        $this->logSkippedCleanup($integration);

        // Remove stale episodes (must be deleted before seasons/series to avoid FK issues)
        if ($integration->import_series && $this->failedSeries === 0) {
            $staleEpisodes = Episode::where('playlist_id', $playlist->id)
                ->where('is_custom', false)
                ->where('import_batch_no', '!=', $this->batchNo);
            $this->stats['episodes_removed'] = $staleEpisodes->count();
            $staleEpisodes->delete();

            // Remove stale seasons
            $staleSeasons = Season::where('playlist_id', $playlist->id)
                ->where('is_custom', false)
                ->where('import_batch_no', '!=', $this->batchNo);
            $this->stats['seasons_removed'] = $staleSeasons->count();
            $staleSeasons->delete();

            // Remove stale series
            $staleSeries = Series::where('playlist_id', $playlist->id)
                ->where('is_custom', false)
                ->where('import_batch_no', '!=', $this->batchNo);
            $this->stats['series_removed'] = $staleSeries->count();
            $staleSeries->delete();

            // Remove stale categories (only those with no remaining series)
            $staleCategories = Category::where('playlist_id', $playlist->id)
                ->where('import_batch_no', '!=', $this->batchNo)
                ->whereDoesntHave('series');
            $this->stats['categories_removed'] = $staleCategories->count();
            $staleCategories->delete();
        }

        // Remove stale channels (movies)
        if ($integration->import_movies && $this->failedMovies === 0) {
            $staleChannels = Channel::where('playlist_id', $playlist->id)
                ->where('is_custom', false)
                ->where('import_batch_no', '!=', $this->batchNo);
            $this->stats['movies_removed'] = $staleChannels->count();
            $staleChannels->delete();

            // Remove stale groups (only those with no remaining channels)
            $staleGroups = Group::where('playlist_id', $playlist->id)
                ->where('custom', false)
                ->where('import_batch_no', '!=', $this->batchNo)
                ->whereDoesntHave('channels');
            $this->stats['groups_removed'] = $staleGroups->count();
            $staleGroups->delete();
        }

        $totalRemoved = $this->stats['movies_removed']
            + $this->stats['series_removed']
            + $this->stats['episodes_removed']
            + $this->stats['seasons_removed']
            + $this->stats['groups_removed']
            + $this->stats['categories_removed'];

        if ($totalRemoved > 0) {
            Log::info('SyncMediaServer: Cleaned up stale records', [
                'integration_id' => $integration->id,
                'movies_removed' => $this->stats['movies_removed'],
                'series_removed' => $this->stats['series_removed'],
                'episodes_removed' => $this->stats['episodes_removed'],
                'seasons_removed' => $this->stats['seasons_removed'],
                'groups_removed' => $this->stats['groups_removed'],
                'categories_removed' => $this->stats['categories_removed'],
            ]);
        }
    }

    /**
     * Validate that selected libraries still exist on the media server.
     * If libraries are missing, send a warning notification.
     */
    protected function validateSelectedLibraries(
        MediaServerIntegration $integration,
        MediaServer $service
    ): void {
        // Skip validation if no libraries are selected (backwards compatibility)
        if (empty($integration->selected_library_ids)) {
            return;
        }

        // Fetch current libraries from the media server
        $currentLibraries = $service->fetchLibraries()->toArray();

        // Check for missing libraries
        $missingIds = $integration->validateSelectedLibraries($currentLibraries);

        if (! empty($missingIds)) {
            // Get names of missing libraries from the cached available_libraries
            $availableLibraries = $integration->available_libraries ?? [];
            $missingNames = collect($availableLibraries)
                ->filter(fn ($lib) => in_array($lib['id'], $missingIds))
                ->pluck('name')
                ->toArray();

            $missingNamesStr = ! empty($missingNames)
                ? implode(', ', $missingNames)
                : implode(', ', $missingIds);

            // Log warning
            Log::warning('SyncMediaServer: Some selected libraries no longer exist', [
                'integration_id' => $integration->id,
                'missing_library_ids' => $missingIds,
                'missing_library_names' => $missingNames,
            ]);

            // Send warning notification to user
            Notification::make()
                ->warning()
                ->title('Missing Libraries Detected')
                ->body("The following libraries no longer exist on {$integration->name}: {$missingNamesStr}. Please update your library selection.")
                ->broadcast($integration->user)
                ->sendToDatabase($integration->user);

            // Track in sync stats
            $this->stats['errors'][] = "Missing libraries: {$missingNamesStr}";
        }
    }

    /**
     * Dispatch TMDB metadata lookup for local media integrations.
     *
     * Only dispatches if:
     * - Integration is local type
     * - auto_fetch_metadata is enabled
     * - TMDB service is configured
     * - Items were actually synced
     */
    protected function dispatchMetadataLookup(
        MediaServerIntegration $integration,
        Playlist $playlist
    ): void {
        if (! $integration->usesLocalPathConfig()) {
            return;
        }

        if (! $integration->auto_fetch_metadata) {
            Log::debug('SyncMediaServer: Skipping metadata lookup (auto_fetch_metadata disabled)', [
                'integration_id' => $integration->id,
            ]);

            // Items may already have ids from a previous sync, so match anyway.
            $this->dispatchSourceMatching($integration);

            return;
        }

        $tmdbService = app(TmdbService::class);
        if (! $tmdbService->isConfigured()) {
            Log::info('SyncMediaServer: Skipping metadata lookup (TMDB API key not configured)', [
                'integration_id' => $integration->id,
            ]);

            Notification::make()
                ->warning()
                ->title('Metadata Lookup Skipped')
                ->body('TMDB API key is not configured. Add your API key in Settings to enable automatic metadata lookup for local media.')
                ->broadcast($integration->user)
                ->sendToDatabase($integration->user);

            // Items may already have ids from a previous sync, so match anyway.
            $this->dispatchSourceMatching($integration);

            return;
        }

        $totalSynced = $this->stats['movies_synced'] + $this->stats['series_synced'];
        if ($totalSynced === 0) {
            Log::debug('SyncMediaServer: Skipping metadata lookup (no items synced)', [
                'integration_id' => $integration->id,
            ]);

            // Items may already have ids from a previous sync, so match anyway.
            $this->dispatchSourceMatching($integration);

            return;
        }

        Log::info('SyncMediaServer: Dispatching TMDB metadata lookup for local-style media', [
            'integration_id' => $integration->id,
            'playlist_id' => $playlist->id,
            'movies_synced' => $this->stats['movies_synced'],
            'series_synced' => $this->stats['series_synced'],
        ]);

        FetchTmdbIds::dispatch(
            vodChannelIds: null,
            seriesIds: null,
            vodPlaylistId: $this->stats['movies_synced'] > 0 ? $playlist->id : null,
            seriesPlaylistId: $this->stats['series_synced'] > 0 ? $playlist->id : null,
            allVodPlaylists: false,
            allSeriesPlaylists: false,
            overwriteExisting: false,
            user: $integration->user,
            // Ids only exist after the lookup completes, so chain one rebuild per
            // toggled-on provider playlist (the integration's own playlist is
            // never the target; it just fills the index).
            postCompletionJobs: $this->sourceMatchingPlaylistIds($integration)
                ->map(fn (int $playlistId) => new MatchMediaServerSources($playlistId))
                ->all(),
        );
    }

    /**
     * Dispatch MatchMediaServerSources for every playlist of the integration
     * owner that prefers media server sources. Used when a sync just changed
     * the media-server side of the index (ids written directly, or ids that
     * already exist because a previous lookup filled them). The integration's
     * own media playlist is excluded: it is a match target, not a provider.
     */
    protected function dispatchSourceMatching(MediaServerIntegration $integration): void
    {
        $this->sourceMatchingPlaylistIds($integration)
            ->each(fn (int $playlistId) => MatchMediaServerSources::dispatch($playlistId));
    }

    /**
     * Ids of the integration owner's playlists that prefer media server
     * sources, i.e. the provider playlists that consume this integration's
     * content. The integration's own media playlist is never included: it is
     * a match target, not a provider.
     *
     * @return Collection<int, int>
     */
    protected function sourceMatchingPlaylistIds(MediaServerIntegration $integration): Collection
    {
        return Playlist::query()
            ->where('user_id', $integration->user_id)
            ->where('prefer_media_server_sources', true)
            ->where('id', '!=', $integration->playlist_id)
            ->orderBy('id')
            ->pluck('id');
    }

    /**
     * Recursively sanitize an array so every string is valid UTF-8.
     * Filenames from remote WebDAV servers (e.g. TorBox) can contain
     * non-UTF-8 byte sequences that break JSON encoding when stored in sync_stats.
     */
    protected function sanitizeForJson(mixed $value): mixed
    {
        if (is_string($value)) {
            return mb_scrub($value, 'UTF-8');
        }

        if (is_array($value)) {
            return array_map(fn ($v) => $this->sanitizeForJson($v), $value);
        }

        return $value;
    }

    public function failed(\Throwable $exception): void
    {
        $integration = MediaServerIntegration::find($this->integrationId);
        if ($integration) {
            $integration->update([
                'status' => 'failed',
                'progress' => 0,
                'movie_progress' => 0,
                'series_progress' => 0,
            ]);
            Notification::make()
                ->danger()
                ->title('Media Server Sync Failed')
                ->body("Sync job for {$integration->name} failed unexpectedly: {$exception->getMessage()}")
                ->broadcast($integration->user)
                ->sendToDatabase($integration->user);
        }
        Log::error('SyncMediaServer: Job failed unexpectedly', [
            'integration_id' => $this->integrationId,
            'error' => $exception->getMessage(),
            'trace' => $exception->getTraceAsString(),
        ]);
    }
}
