<?php

namespace App\Jobs;

use App\Enums\PlaylistSourceType;
use App\Enums\Status;
use App\Enums\SyncRunPhase;
use App\Events\SyncCompleted;
use App\Jobs\Middleware\SkipIfSyncReset;
use App\Models\MediaServerIntegration;
use App\Models\Playlist;
use App\Models\SyncRun;
use App\Services\AlertService;
use App\Services\RustWorker;
use App\Services\SyncPipelineService;
use App\Services\XtreamHealthService;
use App\Settings\GeneralSettings;
use Exception;
use Filament\Notifications\Notification;
use Illuminate\Contracts\Queue\ShouldQueue;
use Illuminate\Foundation\Queue\Queueable;
use Illuminate\Http\Client\RequestException;
use Illuminate\Support\Collection;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\Log;
use Illuminate\Support\Facades\Storage;
use Illuminate\Support\Str;
use Throwable;

class ProcessM3uImport implements ShouldQueue
{
    use Queueable;

    // Don't retry the job on failure
    public $tries = 1;

    // To prevent errors when processing large files, limit imported channels to 50,000
    // NOTE: this only applies to M3U+ files
    //       Xtream API files are not limited
    public $maxItems = PHP_INT_MAX; // Default to no limit

    // Default user agent to use for HTTP requests
    // Used when user agent is not set in the playlist
    public const DEFAULT_USER_AGENT = 'Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/115.0.0.0 Safari/537.36';

    public $userAgent = self::DEFAULT_USER_AGENT;

    // Delete the job if the model is missing
    public $deleteWhenMissingModels = true;

    // Giving a timeout of 60 minutes to the Job to process the file
    public $timeout = 60 * 60;

    // Preprocess the playlist
    public bool $preprocess;

    // Use regex for group matching
    public bool $useRegex;

    // Selected groups for import
    public array $selectedGroups;

    // Included group prefixes for import
    public array $includedGroupPrefixes;

    // Selected groups for import
    public array $selectedVodGroups;

    // Included group prefixes for import
    public array $includedVodGroupPrefixes;

    // Selected categories for import
    public array $selectedCategories;

    // Included category prefixes for import
    public array $includedCategoryPrefixes;

    // Groups we should auto-enable channels for (M3U, any type)
    public Collection $enabledGroups;

    // Live groups we should auto-enable channels for (Xtream API only)
    public Collection $enabledLiveGroups;

    // VOD groups we should auto-enable channels for (Xtream API only)
    public Collection $enabledVodGroups;

    // Enabled URL find & replace rules for this playlist, applied to provider URLs during import
    public Collection $urlFindReplaceRules;

    // EPG mapping enabled by default
    public bool $epgMapEnabled = true;

    // Merging enabled by default
    public bool $canMergeEnabled = true;

    public bool $probeEnabled = true;

    // Import via category instead of all items at once (Xtream API only)
    public bool $importViaCategory = false;

    // Categories we should auto-enable series for
    public Collection $enabledCategories;

    // When the import was queued (microtime); null for jobs queued before this was tracked
    public ?float $queuedAt = null;

    /**
     * Create a new job instance.
     */
    public function __construct(
        public Playlist $playlist,
        public ?bool $force = false,
        public ?bool $isNew = false,
        public ?int $syncRunId = null,
    ) {
        $this->queuedAt = microtime(true);

        // General processing settings
        $this->maxItems = config('dev.max_channels') + 1; // Maximum number of channels allowed for m3u import
        $this->preprocess = $playlist->import_prefs['preprocess'] ?? false;
        $this->useRegex = $playlist->import_prefs['use_regex'] ?? false;
        $this->importViaCategory = $playlist->import_prefs['import_via_category'] ?? false;

        // Selected live groups for import
        $this->selectedGroups = $playlist->import_prefs['selected_groups'] ?? [];
        $this->includedGroupPrefixes = $playlist->import_prefs['included_group_prefixes'] ?? [];

        // Selected VOD groups for import
        $this->selectedVodGroups = $playlist->import_prefs['selected_vod_groups'] ?? [];
        $this->includedVodGroupPrefixes = $playlist->import_prefs['included_vod_group_prefixes'] ?? [];

        // Selected categories for import
        $this->selectedCategories = $playlist->import_prefs['selected_categories'] ?? [];
        $this->includedCategoryPrefixes = $playlist->import_prefs['included_category_prefixes'] ?? [];

        // See if Live channel options set
        if ($this->playlist->enable_channels ?? false) {
            $epgMapEnabled = $playlist->import_prefs['channel_default_mapping_enabled'] ?? null;
            $canMergeEnabled = $playlist->import_prefs['channel_default_merge_enabled'] ?? null;
            $this->epgMapEnabled = $epgMapEnabled !== null ? $epgMapEnabled : true;
            $this->canMergeEnabled = $canMergeEnabled !== null ? $canMergeEnabled : true;

            $probeEnabled = $playlist->import_prefs['channel_default_probe_enabled'] ?? null;
            $this->probeEnabled = $probeEnabled !== null ? $probeEnabled : true;
        }

        // Get the enabled groups and categories for this playlist. Match on the provider
        // name (name_internal), not the user-editable display name, so renamed groups and
        // categories still auto-enable. Legacy rows without name_internal fall back to name.
        $enabledGroups = $playlist->groups()->where('enabled', true)->get(['name', 'name_internal', 'type']);
        $providerName = fn ($record): ?string => $record->name_internal ?: $record->name;
        $this->enabledGroups = $enabledGroups->map($providerName)->filter()->values();
        $this->enabledLiveGroups = $enabledGroups->where('type', 'live')->map($providerName)->filter()->values();
        $this->enabledVodGroups = $enabledGroups->where('type', 'vod')->map($providerName)->filter()->values();
        $this->enabledCategories = $playlist->categories()->where('enabled', true)->get(['name', 'name_internal'])->map($providerName)->filter()->values();

        // URL find & replace rules, applied to provider stream URLs before they're saved
        $this->urlFindReplaceRules = collect($playlist->url_find_replace_rules ?? [])
            ->filter(fn (array $rule): bool => ($rule['enabled'] ?? false) && filled($rule['find'] ?? null));
    }

    /**
     * Skip the import, and the chain it starts, once the user resets the
     * playlist after it was queued.
     *
     * @return array<int, object>
     */
    public function middleware(): array
    {
        return $this->queuedAt !== null ? [$this->syncResetGuard()] : [];
    }

    /**
     * Guard for this import's jobs. Imports queued before queuedAt was tracked
     * only guard the chain they start, from now on.
     */
    private function syncResetGuard(): SkipIfSyncReset
    {
        return new SkipIfSyncReset(Playlist::class, $this->playlist->id, $this->queuedAt ?? microtime(true));
    }

    /**
     * Execute the job.
     */
    public function handle(): void
    {
        // Network playlists don't have M3U files - they get content from assigned networks
        if ($this->playlist->is_network_playlist) {
            Log::info('ProcessM3uImport: Network playlist, skipping M3U import', [
                'playlist_id' => $this->playlist->id,
                'name' => $this->playlist->name,
            ]);
            $this->playlist->update(['status' => Status::Completed]);

            return;
        }

        // Check if this is a media server playlist - these should not be processed via M3U import
        // Media server playlists are synced by the Rust worker's media server sync instead
        if (in_array($this->playlist->source_type, [PlaylistSourceType::Emby, PlaylistSourceType::Jellyfin])) {
            $integration = MediaServerIntegration::where('playlist_id', $this->playlist->id)->first();
            if ($integration) {
                // Dispatch the correct job for media server playlists
                Log::info('ProcessM3uImport: Redirecting media server playlist to the media server sync', [
                    'playlist_id' => $this->playlist->id,
                    'integration_id' => $integration->id,
                ]);
                app(RustWorker::class)->syncMediaServer($integration->id);

                return;
            }

            // No integration found - log warning and abort to prevent data loss
            Log::warning('ProcessM3uImport: Media server playlist has no integration, skipping to prevent data loss', [
                'playlist_id' => $this->playlist->id,
                'source_type' => $this->playlist->source_type?->value,
            ]);

            Notification::make()
                ->warning()
                ->title('Playlist sync skipped')
                ->body("Playlist \"{$this->playlist->name}\" is a media server playlist but no integration was found. Please sync from the Media Server Integrations page.")
                ->broadcast($this->playlist->user)
                ->sendToDatabase($this->playlist->user);

            return;
        }

        // If a SyncRun ID was provided and that run's import phase is already complete,
        // this job was dispatched against a recycled run (startImport() returned an
        // existing active run). Bail out before touching any channel data.
        if ($this->syncRunId !== null) {
            $syncRun = SyncRun::find($this->syncRunId);
            if ($syncRun && $syncRun->isPhaseComplete(SyncRunPhase::Import)) {
                Log::info('ProcessM3uImport: Skipping — import already complete for run, pipeline still active', [
                    'playlist_id' => $this->playlist->id,
                    'sync_run_id' => $this->syncRunId,
                ]);

                return;
            }
        }

        if (! $this->force) {
            // Don't update if currently processing
            if ($this->playlist->isProcessing()) {
                Log::info('ProcessM3uImport: Playlist is currently processing, skipping refresh', [
                    'playlist_id' => $this->playlist->id,
                    'name' => $this->playlist->name,
                ]);

                return;
            }

            // Check if auto sync is enabled, or the playlist hasn't been synced yet
            if (! $this->playlist->auto_sync && $this->playlist->synced) {
                return;
            }
        }

        // Update the playlist status to processing
        $this->playlist->update([
            'status' => Status::Processing,
            'synced' => now(),
            'errors' => null,
            'progress' => 0,
            'vod_progress' => 0,
            'series_progress' => 0,
            'processing' => [
                ...$this->playlist->processing ?? [],
                'live_processing' => false,
                'vod_processing' => false,
                'series_processing' => false,
            ],
        ]);

        // Determine if using Xtream API or M3U+
        if ($this->playlist->xtream) {
            $this->processXtreamApi();
        } else {
            $this->processM3uPlus();
        }
    }

    /**
     * Hand the Xtream API import to the Rust worker (`playlist.import-xtream`) once the base URL
     * is resolved; App\Jobs\RustWorker\PlaylistImportStaged runs the editor-side steps.
     */
    private function processXtreamApi(): void
    {
        // Flag job start time
        $start = now();

        try {
            $playlist = $this->playlist;
            $batchNo = Str::orderedUuid()->toString();

            // Resolve the working base URL (with fallback support)
            $baseUrl = $this->resolveWorkingXtreamUrl($playlist);

            app(RustWorker::class)->importXtreamPlaylist($playlist, $this->xtreamImportOptions($playlist, $baseUrl, $batchNo), [
                'started_at' => (float) $start->format('U.u'),
                'queued_at' => $this->queuedAt,
                'is_new' => (bool) $this->isNew,
                'sync_run_id' => $this->syncRunId,
                'backup' => ! $this->isNew && $playlist->backup_before_sync,
                'chunk_options' => [
                    'auto_sort' => (bool) $playlist->auto_sort,
                    'can_merge_enabled' => $this->canMergeEnabled,
                    'epg_map_enabled' => $this->epgMapEnabled,
                    'probe_enabled' => $this->probeEnabled,
                ],
            ]);
        } catch (Exception $e) {
            self::reportXtreamException($this->playlist, $e->getMessage());
        }
    }

    /**
     * Hand the M3U+ import to the Rust worker (`playlist.import-m3u`): it downloads or opens the
     * file, parses and stages it; App\Jobs\RustWorker\PlaylistImportStaged runs the editor-side
     * steps.
     */
    private function processM3uPlus(): void
    {
        // Flag job start time
        $start = now();

        try {
            $playlist = $this->playlist;
            $batchNo = Str::orderedUuid()->toString();

            app(RustWorker::class)->importM3uPlaylist($playlist, $this->m3uImportOptions($playlist, $batchNo), [
                'mode' => 'm3u',
                'started_at' => (float) $start->format('U.u'),
                'queued_at' => $this->queuedAt,
                'is_new' => (bool) $this->isNew,
                'sync_run_id' => $this->syncRunId,
                'backup' => ! $this->isNew && $playlist->backup_before_sync,
                'chunk_options' => [
                    'auto_sort' => (bool) $playlist->auto_sort,
                    'can_merge_enabled' => $this->canMergeEnabled,
                    'epg_map_enabled' => $this->epgMapEnabled,
                    'probe_enabled' => $this->probeEnabled,
                ],
            ]);
        } catch (Exception $e) {
            self::reportM3uException($this->playlist, $e->getMessage(), $this->syncRunId);
        }
    }

    /**
     * Fail the import with a notification of the provider's answer.
     */
    public static function reportImportError(Playlist $playlist, string $message, string $error): void
    {
        // Log the exception
        logger()->error("Error processing \"{$playlist->name}\": $error");

        // Send notification
        Notification::make()
            ->danger()
            ->title("Error processing \"{$playlist->name}\"")
            ->body($message)
            ->broadcast($playlist->user);
        Notification::make()
            ->danger()
            ->title("Error processing \"{$playlist->name}\"")
            ->body($message)
            ->sendToDatabase($playlist->user);

        // Update the playlist
        $playlist->update([
            'status' => Status::Failed,
            'synced' => now(),
            'errors' => $error,
            'progress' => 0,
            'vod_progress' => 0,
            'series_progress' => 0,
            'processing' => [
                ...$playlist->processing ?? [],
                'live_processing' => false,
                'vod_processing' => false,
                'series_processing' => false,
            ],
        ]);

        // Fire the playlist synced event
        event(new SyncCompleted($playlist));
    }

    /**
     * Fail the Xtream import after an exception, as processXtreamApi() reports it.
     */
    public static function reportXtreamException(Playlist $playlist, string $message): void
    {
        // Log the exception
        logger()->error("Error processing \"{$playlist->name}\": {$message}");

        // Send notification
        Notification::make()
            ->danger()
            ->title("Error processing \"{$playlist->name}\"")
            ->body('Please view your notifications for details.')
            ->broadcast($playlist->user);
        Notification::make()
            ->danger()
            ->title("Error processing \"{$playlist->name}\"")
            ->body($message)
            ->sendToDatabase($playlist->user);

        // Update the playlist
        $playlist->update([
            'status' => Status::Failed,
            'synced' => now(),
            'errors' => $message,
            'progress' => 0,
            'vod_progress' => 0,
            'processing' => [
                ...$playlist->processing ?? [],
                'live_processing' => false,
                'vod_processing' => false,
            ],
        ]);

        // Fire the playlist synced event
        event(new SyncCompleted($playlist));
    }

    /**
     * Fail an M3U import whose file couldn't be downloaded or read.
     */
    public static function reportInvalidPlaylistFile(Playlist $playlist): void
    {
        // Log the exception
        logger()->error("Error processing \"{$playlist->name}\"");

        // Send notification
        $error = 'Invalid playlist file. Unable to read or download your playlist file. Please check the URL or uploaded file and try again.';
        Notification::make()
            ->danger()
            ->title("Error processing \"{$playlist->name}\"")
            ->body('Please view your notifications for details.')
            ->broadcast($playlist->user);
        Notification::make()
            ->danger()
            ->title("Error processing \"{$playlist->name}\"")
            ->body($error)
            ->sendToDatabase($playlist->user);

        // Update the Playlist
        $playlist->update([
            'status' => Status::Failed,
            'channels' => 0, // not using...
            'synced' => now(),
            'errors' => $error,
            'progress' => 100,
            'processing' => [
                ...$playlist->processing ?? [],
                'live_processing' => false,
                'vod_processing' => false,
            ],
        ]);

        // Fire the playlist synced event
        event(new SyncCompleted($playlist));
    }

    /**
     * Fail an M3U import after an exception, as processM3uPlus() reports it.
     */
    public static function reportM3uException(Playlist $playlist, string $message, ?int $syncRunId): void
    {
        // Log the exception
        logger()->error("Error processing \"{$playlist->name}\": {$message}");

        // Send notification
        Notification::make()
            ->danger()
            ->title("Error processing \"{$playlist->name}\"")
            ->body('Please view your notifications for details.')
            ->broadcast($playlist->user);
        Notification::make()
            ->danger()
            ->title("Error processing \"{$playlist->name}\"")
            ->body($message)
            ->sendToDatabase($playlist->user);

        // Update the playlist
        $playlist->update([
            'status' => Status::Failed,
            'synced' => now(),
            'errors' => $message,
            'progress' => 100,
            'processing' => [
                ...$playlist->processing ?? [],
                'live_processing' => false,
                'vod_processing' => false,
            ],
        ]);

        // Fire the playlist synced event
        event(new SyncCompleted($playlist));
        self::failSyncRunIfPresent($syncRunId, $message);
    }

    /**
     * The playlist file to read when it isn't downloaded: the upload, else a local `url`.
     */
    private function localPlaylistFile(Playlist $playlist): ?string
    {
        // Get uploaded file contents
        if ($playlist->uploads && Storage::disk('local')->exists($playlist->uploads)) {
            // Get the contents and the path
            return Storage::disk('local')->path($playlist->uploads);
        }

        return $playlist->url ?: null;
    }

    /**
     * The Rust worker's `playlist.import-m3u` options: where to read the playlist from, and
     * the settings and snapshots this job took when it was queued.
     *
     * @return array<string, mixed>
     */
    private function m3uImportOptions(Playlist $playlist, string $batchNo): array
    {
        if ($playlist->url && str_starts_with($playlist->url, 'http')) {
            $source = [
                'type' => 'download',
                'url' => str($playlist->url)->replace(' ', '%20')->toString(),
                'timeout_seconds' => (int) config('dev.playlist_download_timeout', 900),
            ];
        } else {
            $path = $this->localPlaylistFile($playlist);
            $source = $path !== null ? ['type' => 'file', 'path' => $path] : ['type' => 'missing'];
        }

        return [
            'playlist_id' => $playlist->id,
            'user_id' => $playlist->user_id,
            'batch_no' => $batchNo,
            'source' => $source,
            'file' => Storage::disk('local')->path($playlist->file_path),
            'folder' => Storage::disk('local')->path($playlist->folder_path),
            'user_agent' => empty($playlist->user_agent) ? $this->userAgent : $playlist->user_agent,
            'verify_tls' => ! $playlist->disable_ssl_verification,
            'ignored_file_types' => array_values($playlist->import_prefs['ignored_file_types'] ?? []),
            'max_items' => (int) $this->maxItems,
            'preprocess' => $this->preprocess,
            'use_regex' => $this->useRegex,
            'selected_groups' => array_values($this->selectedGroups),
            'included_group_prefixes' => array_values($this->includedGroupPrefixes),
            'enabled_groups' => $this->enabledGroups->values()->all(),
            'url_rules' => $this->urlFindReplaceRules->map(fn (array $rule): array => [
                'find' => (string) $rule['find'],
                'replace_with' => $rule['replace_with'] ?? null,
                'use_regex' => (bool) ($rule['use_regex'] ?? false),
            ])->values()->all(),
            'enable_channels' => (bool) ($playlist->enable_channels ?? false),
            'auto_sort' => (bool) $playlist->auto_sort,
            'auto_sort_groups' => (bool) $playlist->auto_sort_groups,
            'timezone' => date_default_timezone_get(),
            'throttle' => RustWorker::providerThrottle(),
        ];
    }

    /**
     * The Rust worker's `playlist.import-xtream` options: the playlist's settings and the
     * selections and enabled-group snapshots this job took when it was queued.
     *
     * @return array<string, mixed>
     */
    private function xtreamImportOptions(Playlist $playlist, string $baseUrl, string $batchNo): array
    {
        return [
            'playlist_id' => $playlist->id,
            'user_id' => $playlist->user_id,
            'batch_no' => $batchNo,
            'base_url' => $baseUrl,
            'username' => (string) $playlist->xtream_config['username'],
            'password' => (string) $playlist->xtream_config['password'],
            'output' => $playlist->xtream_config['output'] ?? 'ts',
            'import_options' => array_values($playlist->xtream_config['import_options'] ?? []),
            'user_agent' => empty($playlist->user_agent) ? $this->userAgent : $playlist->user_agent,
            'verify_tls' => ! $playlist->disable_ssl_verification,
            'import_via_category' => $this->importViaCategory,
            'preprocess' => $this->preprocess,
            'use_regex' => $this->useRegex,
            'selected_groups' => array_values($this->selectedGroups),
            'included_group_prefixes' => array_values($this->includedGroupPrefixes),
            'selected_vod_groups' => array_values($this->selectedVodGroups),
            'included_vod_group_prefixes' => array_values($this->includedVodGroupPrefixes),
            'selected_categories' => array_values($this->selectedCategories),
            'included_category_prefixes' => array_values($this->includedCategoryPrefixes),
            'enabled_live_groups' => $this->enabledLiveGroups->values()->all(),
            'enabled_vod_groups' => $this->enabledVodGroups->values()->all(),
            'enabled_categories' => $this->enabledCategories->values()->all(),
            'url_rules' => $this->urlFindReplaceRules->map(fn (array $rule): array => [
                'find' => (string) $rule['find'],
                'replace_with' => $rule['replace_with'] ?? null,
                'use_regex' => (bool) ($rule['use_regex'] ?? false),
            ])->values()->all(),
            'epg_map_enabled' => $this->epgMapEnabled,
            'can_merge_enabled' => $this->canMergeEnabled,
            'probe_enabled' => $this->probeEnabled,
            'enable_channels' => (bool) ($playlist->enable_channels ?? false),
            'enable_vod_channels' => (bool) ($playlist->enable_vod_channels ?? false),
            'enable_series' => (bool) $playlist->enable_series,
            'auto_sort' => (bool) $playlist->auto_sort,
            'auto_sort_groups' => (bool) $playlist->auto_sort_groups,
            'auto_sort_categories' => (bool) $playlist->auto_sort_categories,
            'folder' => Storage::disk('local')->path($playlist->folder_path),
            'timezone' => date_default_timezone_get(),
            'throttle' => RustWorker::providerThrottle(),
        ];
    }

    /**
     * Resolve a working Xtream base URL, trying fallbacks if the primary is unreachable.
     */
    private function resolveWorkingXtreamUrl(Playlist $playlist): string
    {
        $primaryUrl = str($playlist->xtream_config['url'])->replace(' ', '%20')->toString();

        if (empty($playlist->xtream_fallback_urls)) {
            return $primaryUrl;
        }

        $workingUrl = XtreamHealthService::findWorkingUrl($playlist);

        if (! $workingUrl) {
            Log::error('Xtream sync: all URLs unreachable', ['playlist_id' => $playlist->id]);

            return $primaryUrl;
        }

        $workingUrl = rtrim($workingUrl, '/');
        $workingUrl = str($workingUrl)->replace(' ', '%20')->toString();
        if ($workingUrl !== rtrim($primaryUrl, '/')) {
            $playlist->promoteXtreamUrl($workingUrl);
            Log::info("Xtream sync: failover to {$workingUrl}", ['playlist_id' => $playlist->id]);

            return $workingUrl;
        }

        return $primaryUrl;
    }

    /**
     * Start an import chain on the `import` queue, guarded against sync resets, with the
     * failure handling every import chain shares.
     *
     * @param  array<int, object>  $jobs
     */
    public static function dispatchImportChain(Playlist $playlist, array $jobs, ?int $syncRunId, SkipIfSyncReset $guard): void
    {
        // Only capture scalars and the playlist in the catch closure: binding $this would
        // serialize the whole import job into every chained job (see failSyncRunIfPresent()).
        Bus::chain($guard->guard($jobs))
            ->onConnection('redis') // force to use redis connection
            ->onQueue('import')
            ->catch(function (Throwable $e) use ($playlist, $syncRunId) {
                self::handleImportChainFailure($playlist, $syncRunId, $e);
            })->dispatch();
    }

    /**
     * Fail the playlist after a job of its import chain failed.
     */
    public static function handleImportChainFailure(Playlist $playlist, ?int $syncRunId, Throwable $e): void
    {
        $error = "Error processing \"{$playlist->name}\": {$e->getMessage()}";
        Log::error($error);

        Notification::make()
            ->danger()
            ->title("Error processing \"{$playlist->name}\"")
            ->body('Please view your notifications for details.')
            ->broadcast($playlist->user);

        Notification::make()
            ->danger()
            ->title("Error processing \"{$playlist->name}\"")
            ->body($error)
            ->sendToDatabase($playlist->user);

        $playlist->update([
            'status' => Status::Failed,
            'channels' => 0,
            'synced' => now(),
            'errors' => $error,
            'progress' => 100,
            'processing' => [
                ...$playlist->processing ?? [],
                'live_processing' => false,
                'vod_processing' => false,
                'series_processing' => false,
            ],
        ]);

        // Auto retry on HTTP 503
        if (self::isHttp5xx($e)) {
            $playlist->update([
                'processing' => [
                    ...$playlist->processing ?? [],
                    'live_processing' => false,
                    'vod_processing' => false,
                    'series_processing' => false,
                ],
            ]);
            self::scheduleRetry5xx($playlist);
        }

        event(new SyncCompleted($playlist));
        self::failSyncRunIfPresent($syncRunId, $error);
    }

    /**
     * If this import was launched as part of a pre-created SyncRun
     * (the modern upfront-Import flow), mark the run as failed so the
     * UI reflects the failure point rather than leaving phases pending.
     *
     * IMPORTANT: This is static so chain `->catch()` closures can call it
     * via `use ($syncRunId)` without binding `$this` (which would serialize
     * the entire ProcessM3uImport job — including the parsed channel
     * collections — into every chained job's catch handler and exhaust
     * PHP memory during closure serialization).
     */
    private static function failSyncRunIfPresent(?int $syncRunId, string $reason): void
    {
        if ($syncRunId === null) {
            return;
        }

        $run = SyncRun::find($syncRunId);
        if (! $run) {
            return;
        }

        app(SyncPipelineService::class)->fail($run, $reason);
    }

    private static function isHttp5xx(Throwable $e): bool
    {
        if ($e instanceof RequestException) {
            $response = $e->response;
            if ($response) {
                $status = $response->status();

                return $status >= 500 && $status < 600;
            }
        }

        return Str::contains($e->getMessage(), [
            'status code 500',
            'status code 502',
            'status code 503',
            'status code 504',
            'HTTP request returned status code 500',
            'HTTP request returned status code 502',
            'HTTP request returned status code 503',
            'HTTP request returned status code 504',
            '500 Internal Server Error',
            '502 Bad Gateway',
            '503 Service Temporarily Unavailable',
            '504 Gateway Timeout',
            ' 500:',
            ' 502:',
            ' 503:',
            ' 504:',
        ]);
    }

    private static function scheduleRetry5xx(Playlist $playlist): void
    {
        if (! (bool) config('dev.auto_retry_503_enabled', true)) {
            return;
        }

        $max = (int) config('dev.auto_retry_503_max', 3);
        $cooldown = (int) config('dev.auto_retry_503_cooldown_minutes', 10);

        if (($playlist->auto_retry_503_count ?? 0) >= $max) {
            return;
        }

        if ($playlist->auto_retry_503_last_at && $playlist->auto_retry_503_last_at->diffInMinutes(now()) < $cooldown) {
            return;
        }

        $playlist->update([
            'auto_retry_503_count' => ($playlist->auto_retry_503_count ?? 0) + 1,
            'auto_retry_503_last_at' => now(),
        ]);

        $min = (int) config('dev.auto_retry_503_delay_min_seconds', 300);
        $max = (int) config('dev.auto_retry_503_delay_max_seconds', 900);
        $delay = random_int($min, $max);

        dispatch(new self($playlist))
            ->delay(now()->addSeconds($delay));
    }

    /**
     * Handle a job failure — send an alert when imports fail alerts are enabled.
     */
    public function failed(Throwable $exception): void
    {
        self::sendImportFailedAlert($this->playlist, $exception->getMessage());
    }

    /**
     * The import-failed alert, when alerts are on.
     */
    public static function sendImportFailedAlert(Playlist $playlist, string $message): void
    {
        try {
            /** @var GeneralSettings $settings */
            $settings = app(GeneralSettings::class);

            if (! $settings->alerts_on_import_failed) {
                return;
            }

            /** @var AlertService $alertService */
            $alertService = app(AlertService::class);

            if (! $alertService->isEnabled()) {
                return;
            }

            $playlistName = $playlist->name ?? "ID:{$playlist->id}";
            $context = ['playlist' => $playlistName, 'playlist_id' => $playlist->id];
            $encoded = json_encode($context, JSON_PRETTY_PRINT | JSON_UNESCAPED_SLASHES);
            $alert = "[IMPORT FAILED] Playlist \"{$playlistName}\" failed to sync: {$message}\n```\n{$encoded}\n```";

            $alertService->send($alert);
        } catch (Throwable) {
            // Silently ignore.
        }
    }
}
