<?php

namespace App\Jobs;

use App\Enums\Status;
use App\Facades\ProxyFacade;
use App\Interfaces\MediaServer;
use App\Models\MediaServerIntegration;
use App\Models\Playlist;
use App\Services\EmbyJellyfinService;
use App\Services\LocalMediaService;
use App\Services\MediaServerService;
use App\Services\PlexService;
use App\Services\RustWorker;
use App\Services\TmdbService;
use App\Services\WebDavMediaService;
use App\Settings\GeneralSettings;
use Filament\Notifications\Notification;
use Illuminate\Foundation\Queue\Queueable;
use Illuminate\Support\Collection;
use Illuminate\Support\Facades\Log;
use Illuminate\Support\Str;

/**
 * SyncMediaServer Job - The "Engine" for media server syncs
 *
 * Marks the integration as processing, sets its playlist up and hands the rest to the Rust
 * worker (`media-server.sync`): the connection test, the selected-library check and the
 * library sync (into the playlist's groups, channels, categories, series, seasons and
 * episodes). App\Jobs\RustWorker\MediaServerSynced finishes it with completed() or
 * syncFailed(). An AIOStreams sync only reads the manifest, which the worker finishes itself.
 * The worker holds the per-integration lock for as long as the sync runs.
 */
class SyncMediaServer
{
    use Queueable;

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
     * Create a new job instance.
     */
    public function __construct(
        public int $integrationId,
    ) {
        $this->batchNo = Str::orderedUuid()->toString();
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

            // The Rust worker tests the connection and syncs the library from here;
            // App\Jobs\RustWorker\MediaServerSynced finishes the sync
            app(RustWorker::class)->push('media-server.sync', [
                'options' => $this->rustOptions($integration, $playlist, MediaServerService::make($integration)),
                'timezone' => date_default_timezone_get(),
                'timeout' => (int) config('dev.media_server_sync_timeout', 7200),
                'context' => ['integration_id' => $integration->id, 'playlist_id' => $playlist->id],
            ]);
        } catch (\Throwable $e) {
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
     * @param  array{stats: array<string, mixed>, target_deleted: bool, error: ?string, enabled_changed: bool, connected?: bool}  $outcome
     */
    public static function finishFromRust(int $integrationId, int $playlistId, array $outcome): void
    {
        // AIOStreams: the worker stored the manifest and finished the sync itself
        if ($outcome['connected'] ?? false) {
            return;
        }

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
    protected function rustOptions(MediaServerIntegration $integration, Playlist $playlist, MediaServer $service): array
    {
        $client = match (true) {
            $service instanceof EmbyJellyfinService,
            $service instanceof PlexService,
            $service instanceof LocalMediaService,
            $service instanceof WebDavMediaService => $service->rustClientOptions(),
            default => [],
        };

        return [
            'integration_id' => $integration->id,
            'kind' => $integration->type,
            'playlist_id' => $playlist->id,
            'playlist_user_id' => $playlist->user_id,
            'user_id' => $integration->user_id,
            'name' => (string) $integration->name,
            'uses_user_login' => $integration->usesUserLogin(),
            'selected_library_ids' => array_values($integration->selected_library_ids ?? []),
            'available_libraries' => array_values($integration->available_libraries ?? []),
            'aiostreams' => $integration->isAioStreams() ? [
                'manifest_url' => $integration->manifest_url,
                'enable_all_catalogs' => (bool) $integration->aiostreams_enable_all_catalogs,
                'selected_catalog_ids' => array_values($integration->aiostreams_selected_catalog_ids ?? []),
                'rate_limit' => app(GeneralSettings::class)->aiostreams_rate_limit ?? 20,
            ] : null,
            ...$client,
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
     * Ensure a playlist exists for this integration.
     */
    protected function ensurePlaylist(MediaServerIntegration $integration): Playlist
    {
        return $integration->getOrCreatePlaylist();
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
