<?php

namespace App\Jobs;

use App\Enums\PlaylistSourceType;
use App\Enums\Status;
use App\Enums\SyncRunPhase;
use App\Events\SyncCompleted;
use App\Jobs\Middleware\SkipIfSyncReset;
use App\Models\Bouquet;
use App\Models\Category;
use App\Models\Channel;
use App\Models\Group;
use App\Models\Job;
use App\Models\MediaServerIntegration;
use App\Models\Playlist;
use App\Models\PlaylistAlias;
use App\Models\SourceCategory;
use App\Models\SourceGroup;
use App\Models\SyncRun;
use App\Services\AlertService;
use App\Services\RustWorker;
use App\Services\SyncPipelineService;
use App\Services\XtreamHealthService;
use App\Settings\GeneralSettings;
use App\Support\ChannelNumber;
use App\Traits\ProviderRequestDelay;
use Carbon\Carbon;
use Exception;
use Filament\Notifications\Notification;
use Illuminate\Contracts\Queue\ShouldQueue;
use Illuminate\Foundation\Queue\Queueable;
use Illuminate\Http\Client\RequestException;
use Illuminate\Support\Collection;
use Illuminate\Support\Enumerable;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\DB;
use Illuminate\Support\Facades\Http;
use Illuminate\Support\Facades\Log;
use Illuminate\Support\Facades\Storage;
use Illuminate\Support\LazyCollection;
use Illuminate\Support\Str;
use JsonMachine\Items;
use M3uParser\M3uParser;
use M3uParser\Tag\ExtGrp;
use M3uParser\Tag\ExtInf;
use M3uParser\Tag\ExtVlcOpt;
use M3uParser\Tag\KodiDrop;
use Throwable;

class ProcessM3uImport implements ShouldQueue
{
    use ProviderRequestDelay;
    use Queueable;

    // Don't retry the job on failure
    public $tries = 1;

    // To prevent errors when processing large files, limit imported channels to 50,000
    // NOTE: this only applies to M3U+ files
    //       Xtream API files are not limited
    public $maxItems = PHP_INT_MAX; // Default to no limit

    public $maxItemsHit = false;

    // Default user agent to use for HTTP requests
    // Used when user agent is not set in the playlist
    public $userAgent = 'Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/115.0.0.0 Safari/537.36';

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

    // Available groups for the playlist
    public array $groups = [];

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

    // VOD merging enabled by default
    public bool $canMergeVodEnabled = true;

    // Import via category instead of all items at once (Xtream API only)
    public bool $importViaCategory = false;

    // Categories we should auto-enable series for
    public Collection $enabledCategories;

    // M3U Parser instance
    public $m3uParser = null;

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

        // See if VOD channel options set
        if ($this->playlist->enable_vod_channels ?? false) {
            $vodCanMergeEnabled = $playlist->import_prefs['vod_channel_default_merge_enabled'] ?? null;
            $this->canMergeVodEnabled = $vodCanMergeEnabled !== null ? $vodCanMergeEnabled : true;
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
        // Media server playlists should be synced via SyncMediaServer job instead
        if (in_array($this->playlist->source_type, [PlaylistSourceType::Emby, PlaylistSourceType::Jellyfin])) {
            $integration = MediaServerIntegration::where('playlist_id', $this->playlist->id)->first();
            if ($integration) {
                // Dispatch the correct job for media server playlists
                Log::info('ProcessM3uImport: Redirecting media server playlist to SyncMediaServer', [
                    'playlist_id' => $this->playlist->id,
                    'integration_id' => $integration->id,
                ]);
                dispatch(new SyncMediaServer($integration->id));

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
     * @param  string  $message
     * @param  string  $error
     */
    private function sendError($message, $error): void
    {
        self::reportImportError($this->playlist, (string) $message, (string) $error);
    }

    /**
     * Fail the import with a notification of the provider's answer (`sendError()`).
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
        $settings = app(GeneralSettings::class);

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
            'throttle' => [
                'enabled' => (bool) $settings->enable_provider_request_delay,
                'delay_ms' => (int) ($settings->provider_request_delay_ms ?? 0),
                'max_concurrent' => (int) ($settings->provider_max_concurrent_requests ?? 2),
            ],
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
        $settings = app(GeneralSettings::class);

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
            'throttle' => [
                'enabled' => (bool) $settings->enable_provider_request_delay,
                'delay_ms' => (int) ($settings->provider_request_delay_ms ?? 0),
                'max_concurrent' => (int) ($settings->provider_max_concurrent_requests ?? 2),
            ],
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
     * Process the Xtream API
     */
    private function processXtreamApi()
    {
        // Flag job start time
        $start = now();

        // Surround in a try/catch block to catch any exceptions
        try {
            // Get the playlist
            $playlist = $this->playlist;

            // Get the playlist details
            $playlistId = $playlist->id;
            $userId = $playlist->user_id;
            $autoSort = $playlist->auto_sort;
            $batchNo = Str::orderedUuid()->toString();

            // Get the Xtream API credentials
            $user = $playlist->xtream_config['username'];
            $password = $playlist->xtream_config['password'];
            $output = $playlist->xtream_config['output'] ?? 'ts';
            $categoriesToImport = $playlist->xtream_config['import_options'] ?? [];

            // Setup the user agent and SSL verification
            $verify = ! $playlist->disable_ssl_verification;
            $userAgent = empty($playlist->user_agent) ? $this->userAgent : $playlist->user_agent;

            // Resolve the working base URL (with fallback support)
            $baseUrl = $this->resolveWorkingXtreamUrl($playlist);

            // The Rust worker runs the rest of the import when it's enabled
            $rustWorker = app(RustWorker::class);
            if ($rustWorker->isEnabled()) {
                $rustWorker->importXtreamPlaylist($playlist, $this->xtreamImportOptions($playlist, $baseUrl, $batchNo), [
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

                return;
            }

            // Setup the category and stream URLs
            $userInfo = "$baseUrl/player_api.php?username=$user&password=$password";
            $liveCategories = "$baseUrl/player_api.php?username=$user&password=$password&action=get_live_categories";
            $liveStreamsUrl = "$baseUrl/player_api.php?username=$user&password=$password&action=get_live_streams";
            $vodCategories = "$baseUrl/player_api.php?username=$user&password=$password&action=get_vod_categories";
            $vodStreamsUrl = "$baseUrl/player_api.php?username=$user&password=$password&action=get_vod_streams";
            $seriesCategories = "$baseUrl/player_api.php?username=$user&password=$password&action=get_series_categories";

            // Determine which imports are enabled
            $liveStreamsEnabled = in_array('live', $categoriesToImport);
            $vodStreamsEnabled = in_array('vod', $categoriesToImport);
            $seriesStreamsEnabled = in_array('series', $categoriesToImport);

            // Check if pre-processing enabled and no groups selected - if so, we need to get the categories first to determine what to include in the streams import
            $preProcessingLive = $this->preprocess
                && count($this->selectedGroups) === 0
                && count($this->includedGroupPrefixes) === 0;

            $preProcessingVod = $this->preprocess
                && count($this->selectedVodGroups) === 0
                && count($this->includedVodGroupPrefixes) === 0;

            // Get the user info with provider throttling
            $userInfoResponse = $this->withProviderThrottling(fn () => Http::withUserAgent($userAgent)
                ->withOptions(['verify' => $verify])
                ->timeout(30)
                ->throw()->get($userInfo));
            if ($userInfoResponse->ok()) {
                $userInfo = $userInfoResponse->json();
                $update = [
                    'xtream_status' => $userInfo,
                ];
                if (! $playlist->server_timezone) {
                    $update['server_timezone'] = $userInfo['server_info']['timezone'] ?? null;
                }
                $playlist->update($update);
            }

            // If including Live streams, get the categories and streams
            if ($liveStreamsEnabled) {
                $categoriesResponse = $this->withProviderThrottling(fn () => Http::withUserAgent($userAgent)
                    ->withOptions(['verify' => $verify])
                    ->timeout(60 * 5) // set timeout to five minutes
                    ->throw()->get($liveCategories));
                if (! $categoriesResponse->ok()) {
                    $error = $categoriesResponse->body();
                    $message = "Error processing Live categories: $error";
                    $this->sendError($message, $error);

                    return;
                }
                $liveCategories = collect($categoriesResponse->json());

                // Get the live streams and save to a file
                $liveFp = Storage::disk('local')->path("{$playlist->folder_path}/live_streams.json");

                // Make sure the folder exists
                Storage::disk('local')->makeDirectory($playlist->folder_path);

                // Delete the file if it already exists so we can start fresh
                if (Storage::disk('local')->exists($liveFp)) {
                    Storage::disk('local')->delete($liveFp);
                }

                // Only fetch the streams if not pre-processing, otherwise we'll fetch them later after we determine what groups to include
                if (! $preProcessingLive) {
                    if ($this->importViaCategory) {
                        // Build a single-pass generator: fetch each category and yield items directly,
                        // avoiding the need to write and then re-read an intermediate merged file.
                        $liveStreams = (function () use ($liveCategories, $liveStreamsUrl, $userAgent, $verify) {
                            foreach ($liveCategories as $category) {
                                $categoryId = $category['category_id'];
                                $categoryName = $category['category_name'];
                                if ($this->preprocess && ! $this->shouldIncludeChannel($categoryName)) {
                                    continue;
                                }
                                $tempFp = tempnam(sys_get_temp_dir(), 'live_cat_');
                                try {
                                    $this->withProviderThrottling(fn () => Http::withUserAgent($userAgent)
                                        ->sink($tempFp)
                                        ->withOptions(['verify' => $verify])
                                        ->timeout(60) // set timeout to one minute per category
                                        ->throw()->get("$liveStreamsUrl&category_id=$categoryId"));
                                    foreach (Items::fromFile($tempFp) as $item) {
                                        yield $item;
                                    }
                                } finally {
                                    @unlink($tempFp);
                                }
                            }
                        })();
                    } else {
                        $liveResponse = $this->withProviderThrottling(fn () => Http::withUserAgent($userAgent)
                            ->sink($liveFp) // Save the response to a file for later processing
                            ->withOptions(['verify' => $verify])
                            ->timeout(60 * 5) // set timeout to five minutes
                            ->throw()->get($liveStreamsUrl));
                        if (! $liveResponse->ok()) {
                            $error = $liveResponse->body();
                            $message = "Error processing Live streams: $error";
                            $this->sendError($message, $error);

                            return;
                        }
                    }
                    $playlist->update(attributes: ['progress' => 5]);
                } else {
                    $liveFp = null; // we'll fetch the streams later after we determine what groups to include
                }
            }

            // If including VOD, get the categories and streams
            if ($vodStreamsEnabled) {
                $vodCategoriesResponse = $this->withProviderThrottling(fn () => Http::withUserAgent($userAgent)
                    ->withOptions(['verify' => $verify])
                    ->timeout(60) // set timeout to one minute
                    ->throw()->get($vodCategories));
                if (! $vodCategoriesResponse->ok()) {
                    $error = $vodCategoriesResponse->body();
                    $message = "Error processing VOD categories: $error";
                    $this->sendError($message, $error);

                    return;
                }
                $vodCategories = collect($vodCategoriesResponse->json());

                // Get the VOD streams and save to a file
                $vodFp = Storage::disk('local')->path("{$playlist->folder_path}/vod_streams.json");

                // Make sure the folder exists
                Storage::disk('local')->makeDirectory($playlist->folder_path);

                // Delete the file if it already exists so we can start fresh
                if (Storage::disk('local')->exists($vodFp)) {
                    Storage::disk('local')->delete($vodFp);
                }

                // Only fetch the streams if not pre-processing, otherwise we'll fetch them later after we determine what groups to include
                if (! $preProcessingVod) {
                    if ($this->importViaCategory) {
                        // Build a single-pass generator: fetch each category and yield items directly,
                        // avoiding the need to write and then re-read an intermediate merged file.
                        $vodStreams = (function () use ($vodCategories, $vodStreamsUrl, $userAgent, $verify) {
                            foreach ($vodCategories as $category) {
                                $categoryId = $category['category_id'];
                                $categoryName = $category['category_name'];
                                if ($this->preprocess && ! $this->shouldIncludeVod($categoryName)) {
                                    continue;
                                }
                                $tempFp = tempnam(sys_get_temp_dir(), 'vod_cat_');
                                try {
                                    $this->withProviderThrottling(fn () => Http::withUserAgent($userAgent)
                                        ->sink($tempFp)
                                        ->withOptions(['verify' => $verify])
                                        ->timeout(60) // set timeout to one minute per category
                                        ->throw()->get("$vodStreamsUrl&category_id=$categoryId"));
                                    foreach (Items::fromFile($tempFp) as $item) {
                                        yield $item;
                                    }
                                } finally {
                                    @unlink($tempFp);
                                }
                            }
                        })();
                    } else {
                        $vodResponse = $this->withProviderThrottling(fn () => Http::withUserAgent($userAgent)
                            ->sink($vodFp) // Save the response to a file for later processing
                            ->withOptions(['verify' => $verify])
                            ->timeout(60 * 5)
                            ->throw()->get($vodStreamsUrl));
                        if (! $vodResponse->ok()) {
                            $error = $vodResponse->body();
                            $message = "Error processing VOD streams: $error";
                            $this->sendError($message, $error);

                            return;
                        }
                    }
                    $playlist->update(attributes: ['vod_progress' => 5]);
                } else {
                    $vodFp = null; // we'll fetch the streams later after we determine what groups to include
                }
            }

            // If including Series streams, get the categories and streams
            if ($seriesStreamsEnabled) {
                $seriesCategoriesResponse = $this->withProviderThrottling(fn () => Http::withUserAgent($userAgent)
                    ->withOptions(['verify' => $verify])
                    ->timeout(60) // set timeout to one minute
                    ->throw()->get($seriesCategories));
                if (! $seriesCategoriesResponse->ok()) {
                    $error = $seriesCategoriesResponse->body();
                    $message = "Error processing Series categories: $error";
                    $this->sendError($message, $error);

                    return;
                }
                // Some panels return a 200 with malformed entries (null/scalar elements)
                // mixed into the category list. Drop anything that isn't a category array so
                // downstream loops and job builders can rely on the shape.
                $seriesCategories = collect($seriesCategoriesResponse->json())
                    ->filter(fn ($category): bool => is_array($category))
                    ->values();
            } else {
                $seriesCategories = null;
            }

            // Get the groups
            $liveGroups = $liveStreamsEnabled && ! is_string($liveCategories)
                ? $liveCategories
                : collect([]);
            $vodGroups = $vodStreamsEnabled && ! is_string($vodCategories)
                ? $vodCategories
                : collect([]);

            // Setup common field values
            $channelFields = [
                'title' => null,
                'name' => '',
                'url' => null,
                'logo' => null,
                'logo_internal' => null, // internal logo path
                'channel' => null,
                'channel_minor' => null,
                'group' => '',
                'group_internal' => '',
                'stream_id' => null,
                'lang' => null,
                'country' => null,
                'playlist_id' => $playlistId,
                'user_id' => $userId,
                'import_batch_no' => $batchNo,
                'new' => true,
                'enabled' => false, // default to false, will be set to true if group is in enabledGroups or playlist enabled by default set
                'catchup' => null,
                'catchup_source' => null,
                'shift' => 0,
                'tvg_shift' => null,
                'stream_type' => null, // provider `stream_type` (e.g. live, movie, radio_streams)
                'is_vod' => false, // default false
                'container_extension' => null, // default null, will be set for VOD streams
                'year' => null, // new field for year
                'rating' => null, // new field for rating
                'rating_5based' => null, // new field for 5-based rating
                'source_added_at' => null, // provider `added` (VOD only)
                'source_id' => null, // source ID for the channel
                'can_merge' => $this->canMergeEnabled,
                'epg_map_enabled' => $this->epgMapEnabled,
                'probe_enabled' => $this->probeEnabled,
            ];

            // Keep track of channel number
            $channelNo = 0;
            if ($autoSort) {
                $channelFields['sort'] = 0;
            }

            // Get the live/VOD streams - already set to a generator in importViaCategory mode,
            // otherwise read from the downloaded file.
            $liveStreams ??= $liveStreamsEnabled && $liveFp ? Items::fromFile($liveFp) : null;
            $vodStreams ??= $vodStreamsEnabled && $vodFp ? Items::fromFile($vodFp) : null;

            // Process the live streams
            $streamBaseUrl = "$baseUrl/live/$user/$password";
            $vodBaseUrl = "$baseUrl/movie/$user/$password";

            // Create separate collections for live and VOD streams
            $liveCollection = null;
            $vodCollection = null;

            // Live streams collection
            if ($liveStreamsEnabled && $liveStreams) {
                // Get default enable setting for Live channels from the playlist (default to false if not set)
                $liveEnabledByDefault = $playlist->enable_channels ?? false;

                $liveCollection = LazyCollection::make(function () use (
                    $liveStreams,
                    $streamBaseUrl,
                    $liveCategories,
                    $channelFields,
                    $autoSort,
                    $channelNo,
                    $output,
                    $liveEnabledByDefault
                ) {
                    $localChannelNo = $channelNo;
                    foreach ($liveStreams as $item) {
                        // Increment channel number
                        $localChannelNo++;

                        // Get the category
                        $category = $liveCategories->firstWhere('category_id', $item->category_id ?? null);

                        // Determine if the channel should be included
                        if ($this->preprocess && ! $this->shouldIncludeChannel($category['category_name'] ?? '')) {
                            continue;
                        }
                        $channel = [
                            ...$channelFields,
                            'title' => $item->name,
                            'name' => $item->name,
                            'url' => $this->applyUrlFindReplaceRules("$streamBaseUrl/{$item->stream_id}.$output"),
                            'logo_internal' => Str::replace(' ', '%20', $item->stream_icon ?? ''), // internal logo path
                            'group' => $category['category_name'] ?? '',
                            'group_internal' => $category['category_name'] ?? '',
                            'stream_id' => $item->epg_channel_id ?? $item->stream_id, // prefer EPG id for mapping, if set
                            'source_id' => $item->stream_id, // source ID for the channel
                            ...ChannelNumber::toAttributes($item->num ?? null),
                            'catchup' => $item->tv_archive ?? null,
                            'shift' => (int) ($item->tv_archive_duration ?? 0) * 24,
                            // 'tvg_shift' => $item->tvg_shift ?? null, // @TODO: check if this is on Xtream API, not seeing it as a deffinition in the API docs
                            'stream_type' => mb_substr((string) ($item->stream_type ?? ''), 0, 255) ?: null,
                        ];
                        if ($autoSort) {
                            $channel['sort'] = $localChannelNo;
                        }
                        if ($liveEnabledByDefault || $this->enabledLiveGroups->contains($category['category_name'] ?? '')) {
                            $channel['enabled'] = true;
                        }
                        yield $channel;
                    }
                    $this->playlist->update(['progress' => 10]);
                });
            }

            // VOD streams collection
            if ($vodStreamsEnabled && $vodStreams) {
                // Get default enable setting for VOD channels from the playlist (default to false if not set)
                $vodEnabledByDefault = $playlist->enable_vod_channels ?? false;

                $vodCollection = LazyCollection::make(function () use (
                    $vodStreams,
                    $vodBaseUrl,
                    $vodCategories,
                    $channelFields,
                    $autoSort,
                    $channelNo,
                    $vodEnabledByDefault
                ) {
                    $localChannelNo = $channelNo;
                    foreach ($vodStreams as $item) {
                        // Increment channel number
                        $localChannelNo++;

                        // Get the category
                        $category = $vodCategories->firstWhere('category_id', $item->category_id ?? null);

                        // Determine if the channel should be included
                        if ($this->preprocess && ! $this->shouldIncludeVod($category['category_name'] ?? '')) {
                            continue;
                        }
                        $extension = $item->container_extension ?? 'mp4';
                        $channel = [
                            ...$channelFields,
                            'title' => $item->name,
                            'name' => $item->name,
                            'url' => $this->applyUrlFindReplaceRules("$vodBaseUrl/{$item->stream_id}.".$extension),
                            'logo_internal' => Str::replace(' ', '%20', $item->stream_icon ?? ''), // internal logo path
                            'group' => $category['category_name'] ?? '',
                            'group_internal' => $category['category_name'] ?? '',
                            'stream_id' => $item->stream_id,
                            'source_id' => $item->stream_id, // source ID for the channel
                            ...ChannelNumber::toAttributes($item->num ?? null),
                            'is_vod' => true, // mark as VOD
                            'stream_type' => mb_substr((string) ($item->stream_type ?? ''), 0, 255) ?: null,
                            'container_extension' => $extension, // store the container extension
                            'year' => $item->year ?? null, // new field for year
                            'rating' => $item->rating ?? null, // new field for rating
                            'rating_5based' => $item->rating_5based ?? null, // new field for 5-based rating
                            'source_added_at' => is_numeric($item->added ?? null) && (int) $item->added > 0
                                ? Carbon::createFromTimestamp((int) $item->added, config('app.timezone'))->toDateTimeString()
                                : null, // provider `added` (unix timestamp)
                        ];
                        if ($autoSort) {
                            $channel['sort'] = $localChannelNo;
                        }
                        if ($vodEnabledByDefault || $this->enabledVodGroups->contains($category['category_name'] ?? '')) {
                            $channel['enabled'] = true;
                        }
                        yield $channel;
                    }
                    $this->playlist->update(['vod_progress' => 10]);
                });
            }

            $this->processXtreamChannelCollections(
                liveCollection: $liveCollection,
                vodCollection: $vodCollection,
                playlist: $playlist,
                batchNo: $batchNo,
                userId: $userId,
                start: $start,
                seriesCategories: $seriesCategories,
                liveStreamsEnabled: $liveStreamsEnabled,
                vodStreamsEnabled: $vodStreamsEnabled,
                liveGroups: $liveGroups,
                vodGroups: $vodGroups,
            );
        } catch (Exception $e) {
            self::reportXtreamException($this->playlist, $e->getMessage());
        }

    }

    /**
     * Process the M3U+ playlist
     */
    private function processM3uPlus()
    {
        // Flag job start time
        $start = now();

        // Surround in a try/catch block to catch any exceptions
        try {
            // Get the playlist
            $playlist = $this->playlist;

            // Get the playlist details
            $playlistId = $playlist->id;
            $userId = $playlist->user_id;
            $autoSort = $playlist->auto_sort;
            $batchNo = Str::orderedUuid()->toString();

            // The Rust worker runs the rest of the import when it's enabled
            $rustWorker = app(RustWorker::class);
            if ($rustWorker->isEnabled()) {
                $rustWorker->importM3uPlaylist($playlist, $this->m3uImportOptions($playlist, $batchNo), [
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

                return;
            }

            $filePath = null;
            if ($playlist->url && str_starts_with($playlist->url, 'http')) {
                // Normalize the playlist url and get the filename
                $url = str($playlist->url)->replace(' ', '%20');

                // We need to grab the file contents first and set to temp file
                $verify = ! $playlist->disable_ssl_verification;
                $userAgent = empty($playlist->user_agent) ? $this->userAgent : $playlist->user_agent;
                $response = $this->withProviderThrottling(fn () => Http::withUserAgent($userAgent)
                    ->withOptions(['verify' => $verify])
                    ->timeout(config('dev.playlist_download_timeout', 900))
                    ->throw()->get($url->toString()));

                if ($response->ok()) {
                    // Remove previous saved files
                    Storage::disk('local')->deleteDirectory($playlist->folder_path);

                    // Save the file to local storage
                    Storage::disk('local')->put(
                        $playlist->file_path,
                        $response->body()
                    );

                    // Update the file path
                    $filePath = Storage::disk('local')->path($playlist->file_path);
                }
            } else {
                $filePath = $this->localPlaylistFile($playlist);
            }

            // Update progress
            $playlist->update(['progress' => 5]); // set to 5% to start

            // If file path is set, we can process the file
            if ($filePath) {
                // Update progress
                $playlist->update(['progress' => 10]);

                // Setup common field values
                $channelFields = [
                    'title' => null,
                    'name' => '',
                    'url' => null,
                    'logo' => null,
                    'logo_internal' => null,
                    'channel' => null,
                    'channel_minor' => null,
                    'group' => '',
                    'group_internal' => '',
                    'stream_id' => null,
                    'station_id' => null,
                    'lang' => null,
                    'country' => null,
                    'playlist_id' => $playlistId,
                    'user_id' => $userId,
                    'import_batch_no' => $batchNo,
                    'new' => true,
                    'enabled' => false, // default to false, will be set to true if group is in enabledGroups or playlist enabled by default set
                    'extvlcopt' => null,
                    'kodidrop' => null,
                    'catchup' => null,
                    'catchup_source' => null,
                    'shift' => 0,
                    'tvg_shift' => null,
                    'stream_type' => null, // provider `tvg-type` (e.g. live, movies, tvshows)
                    'is_vod' => false, // default false, matches Xtream API path
                    'container_extension' => null,
                    'source_id' => null, // filled by ProcessM3uImportChunk after collision detection
                    'source_key' => null, // pre-hash composite key; set per-channel below
                    'can_merge' => $this->canMergeEnabled,
                    'epg_map_enabled' => $this->epgMapEnabled,
                    'probe_enabled' => $this->probeEnabled,
                ];
                if ($autoSort) {
                    $channelFields['sort'] = 0;
                }

                // Extract the channels and groups from the m3u
                $excludeFileTypes = $playlist->import_prefs['ignored_file_types'] ?? [];
                $liveEnabledByDefault = $playlist->enable_channels ?? false;
                $collection = LazyCollection::make(function () use (
                    $filePath,
                    $channelFields,
                    $excludeFileTypes,
                    $autoSort,
                    $liveEnabledByDefault,
                ) {
                    // Keep track of channel number
                    $channelNo = 0;

                    // Setup the attribute -> key mapping
                    $attributes = [
                        'name' => 'tvg-name',
                        'stream_id' => 'tvg-id',
                        'station_id' => 'tvc-guide-stationid', // import Gracenote station ID if available
                        'logo_internal' => 'tvg-logo',
                        'group' => 'group-title',
                        'group_internal' => 'group-title',
                        'channel' => 'tvg-chno',
                        'lang' => 'tvg-language',
                        'country' => 'tvg-country',
                        'catchup' => 'catchup',
                        'catchup_source' => 'catchup-source',
                        'tvg_shift' => 'tvg-shift', // used for EPG shift in hrs (can be negative)
                        'stream_type' => 'tvg-type', // provider stream type, the user's tvg_type overrides it on output
                    ];

                    // Parse the M3U file
                    // NOTE: max line length is set to 65536 to prevent memory issues
                    $this->m3uParser = new M3uParser;
                    $this->m3uParser->addDefaultTags();
                    $count = 0;
                    foreach ($this->m3uParser->parseFile($filePath, max_length: 65536) as $item) {
                        // Increment channel number
                        $channelNo++;

                        $url = $item->getPath();
                        if (is_string($url)) {
                            if (str_starts_with($url, 'http//')) {
                                $url = 'http://'.substr($url, strlen('http//'));
                            } elseif (str_starts_with($url, 'https//')) {
                                $url = 'https://'.substr($url, strlen('https//'));
                            }
                        }
                        foreach ($excludeFileTypes as $excludeFileType) {
                            if (str_ends_with($url, $excludeFileType)) {
                                continue 2;
                            }
                        }
                        $channel = [
                            ...$channelFields,
                            'url' => $this->applyUrlFindReplaceRules($url),
                        ];
                        $extvlcopt = [];
                        $kodidrop = [];
                        foreach ($item->getExtTags() as $extTag) {
                            if ($extTag instanceof ExtGrp) {
                                // Set group, will be overridden by ExtInf `group-title` attribute, if present
                                $channel['group'] = $extTag->getValue();
                                $channel['group_internal'] = $extTag->getValue();
                            }
                            if ($extTag instanceof ExtInf) {
                                $channel['title'] = $extTag->getTitle();
                                foreach ($attributes as $key => $attribute) {
                                    if ($extTag->hasAttribute($attribute)) {
                                        if ($attribute === 'tvg-chno') {
                                            // Over-the-air sub-channels ("5.1") keep their minor part. An
                                            // empty value still imports as 0, as the plain int cast did.
                                            [$major, $channel['channel_minor']] = ChannelNumber::parse($extTag->getAttribute($attribute));
                                            $channel['channel'] = $major ?? 0;
                                        } elseif ($attribute === 'tvg-logo') {
                                            $channel[$key] = Str::replace(' ', '%20', trim($extTag->getAttribute($attribute)));
                                        } else {
                                            $channel[$key] = str_replace(
                                                [',', '"', "'"],
                                                '',
                                                trim($extTag->getAttribute($attribute))
                                            );
                                        }
                                    }
                                }

                                // Provider data, so keep it within the varchar(255) column (an over-long
                                // value would fail the whole chunk's upsert on Postgres).
                                $channel['stream_type'] = mb_substr((string) $channel['stream_type'], 0, 255) ?: null;

                                // Catch-up window, stored in hours. Providers use different attributes
                                // for it, all in days: 'catchup-days', 'tvg-rec' and the older SIPTV
                                // 'timeshift' (as read by Kodi IPTV Simple, TiviMate and IPTVnator).
                                // 'tvg-shift' is the EPG time offset (tvg_shift above), not catchup.
                                // Xtream's 'tv_archive_duration' is also days (see
                                // XtreamApiController::resolveTvArchiveDuration, #1389) and is
                                // converted days→hours at the Xtream ingest site. Check in Kodi's
                                // precedence order and stop at the first one present.
                                foreach ([
                                    'catchup-days' => 24,
                                    'tvg-rec' => 24,
                                    'timeshift' => 24,
                                ] as $shiftAttribute => $hoursPerUnit) {
                                    if ($extTag->hasAttribute($shiftAttribute)) {
                                        $channel['shift'] = (int) trim($extTag->getAttribute($shiftAttribute)) * $hoursPerUnit;
                                        break;
                                    }
                                }
                            }
                            if ($extTag instanceof ExtVlcOpt) {
                                $extvlcopt[] = [
                                    'key' => $extTag->getKey(),
                                    'value' => $extTag->getValue(),
                                ];
                            }
                            if ($extTag instanceof KodiDrop) {
                                $kodidrop[] = [
                                    'key' => $extTag->getKey(),
                                    'value' => $extTag->getValue(),
                                ];
                            }
                        }
                        if (count($extvlcopt) > 0) {
                            $channel['extvlcopt'] = json_encode($extvlcopt);
                        }
                        if (count($kodidrop) > 0) {
                            $channel['kodidrop'] = json_encode($kodidrop);
                        }
                        if (! isset($channel['title'])) {
                            // Name is required, fallback to stream ID if available, otherwise set to title
                            // Channel will be skipped on import of not set to something...
                            $channel['title'] = $channel['stream_id'] ?? $channel['name'];
                        }

                        // Get the channel group and determine if the channel should be included
                        $channelGroup = explode(';', $channel['group']);
                        if (count($channelGroup) > 0) {
                            foreach ($channelGroup as $chGroup) {
                                // Add group to list
                                $this->groups[] = $chGroup;

                                // Check if preprocessing, and should include group
                                if ($this->preprocess && ! $this->shouldIncludeChannel($chGroup)) {
                                    continue;
                                }

                                // Check if max channels reached
                                if ($count++ >= $this->maxItems) {
                                    $this->maxItemsHit = true;

                                    continue;
                                }

                                // Set the source key - hashing and collision detection happen in assignCollisionSourceIds()
                                $channel['source_key'] = $channel['title'].$channel['name'].$chGroup;

                                // Update group name to the singular name and return the channel
                                $channel['group'] = $chGroup;
                                $channel['group_internal'] = $chGroup;

                                // Set channel number, if auto sort is enabled
                                if ($autoSort) {
                                    $channel['sort'] = $channelNo;
                                }

                                // Auto-enable if in enabled group or playlist enabled by default set
                                // NOTE: M3U have no concept of live vs VOD channels, so we check the general enabled groups list and the general playlist enabled by default setting for live channels
                                if ($liveEnabledByDefault) {
                                    $channel['enabled'] = true;
                                } elseif ($this->enabledGroups->contains($channel['group'] ?? '')) {
                                    $channel['enabled'] = true;
                                }

                                // Return the channel
                                yield $channel;
                            }
                        } else {
                            // Add group to list
                            $this->groups[] = $channel['group'];

                            // Check if preprocessing, and should include group
                            if ($this->preprocess && ! $this->shouldIncludeChannel($channel['group'])) {
                                continue;
                            }

                            // Check if max channels reached
                            if ($count++ >= $this->maxItems) {
                                $this->maxItemsHit = true;

                                continue;
                            }

                            // Set the source key - hashing and collision detection happen in assignCollisionSourceIds()
                            $channel['source_key'] = $channel['title'].$channel['name'].$channel['group'];

                            // Set channel number, if auto sort is enabled
                            if ($autoSort) {
                                $channel['sort'] = $channelNo;
                            }

                            // Auto-enable if in enabled group or playlist enabled by default set
                            // NOTE: M3U have no concept of live vs VOD channels, so we check the general enabled groups list and the general playlist enabled by default setting for live channels
                            if ($liveEnabledByDefault) {
                                $channel['enabled'] = true;
                            } elseif ($this->enabledGroups->contains($channel['group'] ?? '')) {
                                $channel['enabled'] = true;
                            }

                            // Return the channel
                            yield $channel;
                        }
                    }
                });
                $this->processChannelCollection($collection, $playlist, $batchNo, $userId, $start);
            } else {
                self::reportInvalidPlaylistFile($playlist);

                return;
            }
        } catch (Exception $e) {
            self::reportM3uException($this->playlist, $e->getMessage(), $this->syncRunId);
        }

    }

    /**
     * Process the Xtream API channel collections (live and VOD separately)
     */
    private function processXtreamChannelCollections(
        ?LazyCollection $liveCollection,
        ?LazyCollection $vodCollection,
        Playlist $playlist,
        string $batchNo,
        int $userId,
        Carbon $start,
        ?Collection $seriesCategories = null,
        bool $liveStreamsEnabled = false,
        bool $vodStreamsEnabled = false,
        ?Collection $liveGroups = null,
        ?Collection $vodGroups = null,
    ) {
        // Get the playlist ID
        $playlistId = $playlist->id;

        // SourceGroup rename detection + upsert + stale cleanup runs before the lazy
        // generators are iterated so shouldIncludeChannel() / shouldIncludeVod() see
        // post-rename selected-group names on the first sync after a provider rename.
        [$this->selectedGroups, $liveGroupsByName, $liveRenames] = $this->syncSourceGroupType(
            $liveGroups ?? collect(), 'live', 'selected_groups', $this->selectedGroups, $playlist
        );
        [$this->selectedVodGroups, $vodGroupsByName, $vodRenames] = $this->syncSourceGroupType(
            $vodGroups ?? collect(), 'vod', 'selected_vod_groups', $this->selectedVodGroups, $playlist
        );

        // The enabled-groups snapshot (built in the constructor, before this sync's
        // provider data was even fetched) is still keyed by each group's pre-rename
        // name. Without this, a group renamed by the provider in this same sync would
        // still be enabled in the database, but its new VOD/live channels would fail
        // the enabled-group name match below and come in disabled (issue #1649).
        $this->applyRenamesToEnabledGroupSnapshot($liveRenames, 'live');
        $this->applyRenamesToEnabledGroupSnapshot($vodRenames, 'vod');

        // Setup group sort, if Playlist auto sort is enabled
        // Xtream groups take their position from the provider's category order; the counter
        // only numbers groups the provider list does not cover (after the provider range).
        $groupOrder = null;
        $livePositions = [];
        $vodPositions = [];
        if ($playlist->auto_sort_groups) {
            $liveGroupCount = ($liveGroups ?? collect())->count();
            $livePositions = $this->providerCategoryPositions($liveGroups ?? collect());
            $vodPositions = $this->providerCategoryPositions($vodGroups ?? collect(), $liveGroupCount);
            $groupOrder = $liveGroupCount + ($vodGroups ?? collect())->count() + 1;
        }
        $autoSort = $playlist->auto_sort;

        // Determine if we should create the channels and groups in the database
        $preProcessingLive = $this->preprocess
            && count($this->selectedGroups) === 0
            && count($this->includedGroupPrefixes) === 0;

        // Process live streams collection
        if ($liveStreamsEnabled && $liveCollection) {
            $liveCollection->groupBy('group')->chunk(10)->each(function (LazyCollection $grouped) use ($userId, $playlistId, $batchNo, $preProcessingLive, &$groupOrder, $liveGroupsByName, $autoSort, $livePositions) {
                $grouped->each(function ($channels, $groupName) use ($userId, $playlistId, $batchNo, $preProcessingLive, &$groupOrder, $liveGroupsByName, $autoSort, $livePositions) {
                    // Add group and associated channels
                    if (! $preProcessingLive) {
                        // For Xtream, try matching by stable source_group_id first so groups
                        // survive provider-side renames without orphaning their channels.
                        $sourceGroupId = $liveGroupsByName->get($groupName, [])['category_id'] ?? null;
                        $group = null;
                        if ($sourceGroupId !== null) {
                            $group = Group::withTrashed()->where([
                                'source_group_id' => $sourceGroupId,
                                'playlist_id' => $playlistId,
                                'user_id' => $userId,
                                'custom' => false,
                                'type' => 'live',
                            ])->first();
                        }
                        if (! $group) {
                            $group = Group::withTrashed()->where([
                                'name_internal' => $groupName ?? '',
                                'playlist_id' => $playlistId,
                                'user_id' => $userId,
                                'custom' => false,
                                'type' => 'live',
                            ])->first();
                        }
                        if (! $group) {
                            $data = [
                                'name' => $groupName ?? '',
                                'name_internal' => $groupName ?? '',
                                'source_group_id' => $sourceGroupId,
                                'playlist_id' => $playlistId,
                                'user_id' => $userId,
                                'import_batch_no' => $batchNo,
                                'new' => true,
                                'type' => 'live', // Set group type to live
                            ];
                            $sortOrder = $this->resolveGroupSortOrder($sourceGroupId, $livePositions, $groupOrder);
                            if ($sortOrder !== null) {
                                $data['sort_order'] = $sortOrder;
                            }
                            $group = Group::create($data);
                        } else {
                            $data = [
                                'import_batch_no' => $batchNo,
                                'new' => false,
                                'source_group_id' => $sourceGroupId,
                            ];
                            // If the provider renamed the group, sync name_internal and name
                            // (name is only updated when the user hasn't customised it)
                            if ($group->name_internal !== ($groupName ?? '')) {
                                $data['name_internal'] = $groupName ?? '';
                                if ($group->name === $group->name_internal) {
                                    $data['name'] = $groupName ?? '';
                                }
                            }
                            if ($group->trashed()) {
                                $group->restore();
                                $data['new'] = true; // if restoring, mark as new to trigger any new group logic in downstream processing
                            }
                            $sortOrder = $this->resolveGroupSortOrder($sourceGroupId, $livePositions, $groupOrder);
                            if ($sortOrder !== null) {
                                $data['sort_order'] = $sortOrder;
                            }
                            $group->update($data);
                        }
                        $channels->chunk(50)->each(function ($chunk) use ($playlistId, $batchNo, $group, $autoSort) {
                            Job::create([
                                'title' => "Processing live channel import for group: {$group->name}",
                                'batch_no' => $batchNo,
                                'payload' => $chunk->toArray(),
                                'variables' => [
                                    'groupId' => $group->id,
                                    'groupName' => $group->name,
                                    'playlistId' => $playlistId,
                                    'type' => 'live', // Mark as live job
                                    'autoSort' => $autoSort,
                                ],
                            ]);
                        });
                    }
                });
            });
        }

        // Determine if we should create the channels and groups in the database
        $preProcessingVod = $this->preprocess
            && count($this->selectedVodGroups) === 0
            && count($this->includedVodGroupPrefixes) === 0;

        // Process VOD streams collection
        if ($vodStreamsEnabled && $vodCollection) {
            $vodCollection->groupBy('group')->chunk(10)->each(function (LazyCollection $grouped) use ($userId, $playlistId, $batchNo, $preProcessingVod, &$groupOrder, $vodGroupsByName, $autoSort, $vodPositions) {
                $grouped->each(function ($channels, $groupName) use ($userId, $playlistId, $batchNo, $preProcessingVod, &$groupOrder, $vodGroupsByName, $autoSort, $vodPositions) {
                    // Add group and associated channels
                    if (! $preProcessingVod) {
                        // For Xtream, try matching by stable source_group_id first so groups
                        // survive provider-side renames without orphaning their channels.
                        $sourceGroupId = $vodGroupsByName->get($groupName, [])['category_id'] ?? null;
                        $group = null;
                        if ($sourceGroupId !== null) {
                            $group = Group::withTrashed()->where([
                                'source_group_id' => $sourceGroupId,
                                'playlist_id' => $playlistId,
                                'user_id' => $userId,
                                'custom' => false,
                                'type' => 'vod',
                            ])->first();
                        }
                        if (! $group) {
                            $group = Group::withTrashed()->where([
                                'name_internal' => $groupName ?? '',
                                'playlist_id' => $playlistId,
                                'user_id' => $userId,
                                'custom' => false,
                                'type' => 'vod',
                            ])->first();
                        }
                        if (! $group) {
                            $data = [
                                'name' => $groupName ?? '',
                                'name_internal' => $groupName ?? '',
                                'source_group_id' => $sourceGroupId,
                                'playlist_id' => $playlistId,
                                'user_id' => $userId,
                                'import_batch_no' => $batchNo,
                                'new' => true,
                                'type' => 'vod', // Set group type to vod
                            ];
                            $sortOrder = $this->resolveGroupSortOrder($sourceGroupId, $vodPositions, $groupOrder);
                            if ($sortOrder !== null) {
                                $data['sort_order'] = $sortOrder;
                            }
                            $group = Group::create($data);
                        } else {
                            $data = [
                                'import_batch_no' => $batchNo,
                                'new' => false,
                                'source_group_id' => $sourceGroupId,
                            ];
                            // If the provider renamed the group, sync name_internal and name
                            // (name is only updated when the user hasn't customised it)
                            if ($group->name_internal !== ($groupName ?? '')) {
                                $data['name_internal'] = $groupName ?? '';
                                if ($group->name === $group->name_internal) {
                                    $data['name'] = $groupName ?? '';
                                }
                            }
                            if ($group->trashed()) {
                                $group->restore();
                                $data['new'] = true; // if restoring, mark as new to trigger any new group logic in downstream processing
                            }
                            $sortOrder = $this->resolveGroupSortOrder($sourceGroupId, $vodPositions, $groupOrder);
                            if ($sortOrder !== null) {
                                $data['sort_order'] = $sortOrder;
                            }
                            $group->update($data);
                        }
                        $channels->chunk(50)->each(function ($chunk) use ($playlistId, $batchNo, $group, $autoSort) {
                            Job::create([
                                'title' => "Processing VOD channel import for group: {$group->name}",
                                'batch_no' => $batchNo,
                                'payload' => $chunk->toArray(),
                                'variables' => [
                                    'groupId' => $group->id,
                                    'groupName' => $group->name,
                                    'playlistId' => $playlistId,
                                    'type' => 'vod', // Mark as VOD job
                                    'autoSort' => $autoSort,
                                ],
                            ]);
                        });
                    }
                });
            });
        }

        // The batch the provider categories carry before this sync stamps them: the previous
        // series sync's. ProcessM3uImportComplete only counts series that sync still listed
        // toward the removed-series threshold.
        $previousSeriesBatchNo = Category::where('playlist_id', $playlist->id)
            ->whereNotNull('source_category_id')
            ->where('import_batch_no', '!=', $batchNo)
            ->max('import_batch_no');

        // Create the series categories (needed for pre-processing)
        if ($seriesCategories && $seriesCategories->count() > 0) {
            // Source categories first, so renames reach the selections before they are checked below
            $this->syncSourceCategories($seriesCategories, $playlist);

            $seriesPositions = $playlist->auto_sort_categories
                ? $this->providerCategoryPositions($seriesCategories)
                : [];

            foreach ($seriesCategories as $category) {
                // Only create category if not preprocessing, or if the category is selected
                if (! $this->preprocess || $this->shouldIncludeSeries($category['category_name'] ?? '')) {
                    $cat = Category::where([
                        'playlist_id' => $playlist->id,
                        'source_category_id' => $category['category_id'],
                    ])->first();
                    $sortOrder = $seriesPositions[(string) $category['category_id']] ?? null;
                    if (! $cat) {
                        $cat = Category::create([
                            'playlist_id' => $playlist->id,
                            'name' => $category['category_name'],
                            'name_internal' => $category['category_name'],
                            'source_category_id' => $category['category_id'],
                            'user_id' => $playlist->user_id,
                            'import_batch_no' => $batchNo,
                            ...($sortOrder !== null ? ['sort_order' => $sortOrder] : []),
                        ]);
                    } else {
                        $cat->update([
                            'name_internal' => $category['category_name'],
                            'import_batch_no' => $batchNo,
                            ...($sortOrder !== null ? ['sort_order' => $sortOrder] : []),
                        ]);
                    }
                }
            }
        }

        // Check if preprocessing, and no prefixes or groups selected yet
        if ($preProcessingLive && $preProcessingVod) {
            // Flag as complete and notify user
            $completedIn = $start->diffInSeconds(now());
            $completedInRounded = round($completedIn, 2);
            $playlist->update([
                'status' => Status::Completed,
                'channels' => 0, // not using...
                'synced' => now(),
                'errors' => null,
                'sync_time' => $completedIn,
                'progress' => $liveStreamsEnabled ? 100 : 0,
                'vod_progress' => $vodStreamsEnabled ? 100 : 0,
                'processing' => [
                    ...$playlist->processing ?? [],
                    'live_processing' => false,
                    'vod_processing' => false,
                ],
            ]);

            // Send notification
            $message = "\"{$playlist->name}\" has been preprocessed successfully. You can now select the groups you would like to import and process the playlist again to import your selected groups. Preprocessing completed in {$completedInRounded} seconds.";
            Notification::make()
                ->success()
                ->title('Playlist Preprocessing Completed')
                ->body($message)
                ->broadcast($playlist->user);
            Notification::make()
                ->success()
                ->title('Playlist Preprocessing Completed')
                ->body($message)
                ->sendToDatabase($playlist->user);

            return;
        }

        // Flag any previously marked new items as not new
        $this->clearPreviousNewFlags($playlist, $batchNo);

        // Create the jobs array
        $jobs = [];

        // Check if we need to create a backup first (don't include first time syncs)
        if (! $this->isNew && $playlist->backup_before_sync) {
            $jobs[] = new CreateBackup(includeFiles: false);
        }

        // Get the live jobs for the batch
        if ($liveStreamsEnabled) {
            $liveJobsWhere = [
                ['batch_no', '=', $batchNo],
                ['variables', '!=', null],
                ['variables->type', '=', 'live'],
            ];
            $liveBatchCount = Job::where($liveJobsWhere)->count();
            $liveJobsBatch = Job::where($liveJobsWhere)->select('id')->cursor();
            $liveJobsBatch->chunk(100)->each(function ($chunk) use (&$jobs, $liveBatchCount) {
                $jobs[] = new ProcessM3uImportChunk($chunk->pluck('id')->toArray(), $liveBatchCount);
            });
        }

        // Get the VOD jobs for the batch
        if ($vodStreamsEnabled) {
            $vodJobsWhere = [
                ['batch_no', '=', $batchNo],
                ['variables', '!=', null],
                ['variables->type', '=', 'vod'],
            ];
            $vodBatchCount = Job::where($vodJobsWhere)->count();
            $vodJobsBatch = Job::where($vodJobsWhere)->select('id')->cursor();
            $vodJobsBatch->chunk(100)->each(function ($chunk) use (&$jobs, $vodBatchCount) {
                $jobs[] = new ProcessM3uVodImportChunk($chunk->pluck('id')->toArray(), $vodBatchCount);
            });
        }

        // Run series-discovery chunks BEFORE ProcessM3uImportComplete so that Series rows
        // exist in the DB by the time the SyncPipeline is built. This guarantees the
        // FindReplace phase can see (and rewrite) series titles before STRM filenames are
        // generated. See SYNC_RUN_SUMMARY.md for full pipeline ordering rationale.
        $seriesCategoryCount = 0;
        if ($seriesCategories) {
            $seriesCategoriesToImport = $seriesCategories
                ->filter(fn ($category): bool => ! $this->preprocess
                    || $this->shouldIncludeSeries($category['category_name'] ?? ''))
                ->values();
            $seriesCategoryCount = $seriesCategoriesToImport->count();

            $jobs = [...$jobs, ...self::seriesChunkJobs($seriesCategoriesToImport->map(fn ($category): array => [
                'category_id' => $category['category_id'],
                'category_name' => $category['category_name'],
                // Check if category is auto-enabled
                'auto_enable' => (bool) ($this->playlist->enable_series
                    || $this->enabledCategories->contains($category['category_name'] ?? '')),
            ])->all(), $playlistId, $batchNo)];
        }

        // Last job in the batch — builds and starts the SyncPipeline using the populated DB.
        $jobs[] = new ProcessM3uImportComplete(
            userId: $userId,
            playlistId: $playlistId,
            batchNo: $batchNo,
            start: $start,
            maxHit: $this->maxItemsHit,
            isNew: $this->isNew,
            runningLiveImport: $liveStreamsEnabled,
            runningVodImport: $vodStreamsEnabled,
            // Only finalize series_progress at 100 when series categories were actually
            // imported. A disabled series import, or an enabled one that resolved to zero
            // selected/available categories, must leave series_progress at its start value
            // (0) so the UI does not show a completed phase that never ran.
            runningSeriesImport: $seriesCategoryCount > 0,
            syncRunId: $this->syncRunId,
            previousSeriesBatchNo: $previousSeriesBatchNo,
        );

        // Start the chain!
        // NOTE: Only capture scalar/lightweight values in the catch closure's `use()`
        // clause. Referencing $this here would serialize the entire ProcessM3uImport
        // job (including parsed channel collections) into the chain's catch handler
        // and OOM the worker during closure serialization.
        self::dispatchImportChain($playlist, $jobs, $this->syncRunId, $this->syncResetGuard());
    }

    /**
     * Sync the playlist's source categories with the provider's series categories, the
     * same way syncSourceGroupType() does for live and VOD groups: rows the provider no
     * longer lists are pruned, and a category the provider renamed (same id, new name) has
     * its new name carried into the selections that stored the old one.
     *
     * Only called with a non-empty feed, so a provider that answers with nothing never
     * wipes the list.
     *
     * @param  Collection<int, array<string, mixed>>  $categories  the provider's get_series_categories entries
     */
    private function syncSourceCategories(Collection $categories, Playlist $playlist): void
    {
        $playlistId = $playlist->id;
        $categories = $categories
            ->filter(fn ($category) => ($category['category_id'] ?? null) !== null && ($category['category_name'] ?? null) !== null)
            ->unique('category_id')
            ->values();

        SourceCategory::where('playlist_id', $playlistId)
            ->whereNotIn('source_category_id', $categories->pluck('category_id'))
            ->delete();

        $existingNames = SourceCategory::where('playlist_id', $playlistId)
            ->pluck('name', 'source_category_id');

        $renames = [];
        foreach ($categories as $category) {
            $oldName = $existingNames->get($category['category_id']);
            if ($oldName !== null && $oldName !== $category['category_name']) {
                $renames[$oldName] = $category['category_name'];
            }
        }

        foreach ($categories->chunk(50) as $chunk) {
            SourceCategory::upsert(
                $chunk->map(fn ($category) => [
                    'name' => $category['category_name'],
                    'playlist_id' => $playlistId,
                    'source_category_id' => $category['category_id'],
                ])->all(),
                uniqueBy: ['source_category_id', 'playlist_id'],
                update: ['name'],
            );
        }

        if (empty($renames)) {
            return;
        }

        $this->selectedCategories = array_values(array_map(
            fn ($name) => $renames[$name] ?? $name,
            $this->selectedCategories
        ));
        $importPrefs = $playlist->import_prefs ?? [];
        if (isset($importPrefs['selected_categories'])) {
            $playlist->update(['import_prefs' => array_merge($importPrefs, ['selected_categories' => $this->selectedCategories])]);
            $playlist->refresh();
        }

        Bouquet::applyProviderRenames($playlistId, 'series', $renames);
        PlaylistAlias::applyProviderGroupRenames($playlistId, 'series', $renames);
    }

    /**
     * Sync SourceGroup rows for one stream type ('live' or 'vod').
     *
     * - Detects provider-side renames via stable source_group_id and propagates them
     *   into import_prefs and the in-memory selected-groups array so the current sync
     *   includes channels from renamed groups without waiting for the next run.
     * - Upserts current categories, skipping null category_id entries to avoid
     *   overwriting a valid source_group_id with null on an ON CONFLICT UPDATE.
     * - Deletes stale rows: id-tracked rows whose source_group_id is no longer in
     *   the feed, and legacy null-id rows (pre-migration or M3U+ origin) whose name
     *   no longer appears in the feed.
     *
     * @param  Collection  $groups  Provider category list for this type.
     * @param  string  $type  'live' or 'vod'.
     * @param  string  $selectedKey  import_prefs key ('selected_groups' or 'selected_vod_groups').
     * @param  array  $currentSelected  Current value of $this->selectedGroups or $this->selectedVodGroups.
     * @return array{0: list<string>, 1: Collection, 2: array<string, string>} Updated selected-groups array, a
     *                                                                         category_name-keyed map for O(1)
     *                                                                         lookup, and the old-name => new-name
     *                                                                         rename map (callers also use this to
     *                                                                         keep any other old-name snapshot, such
     *                                                                         as $this->enabledGroups, in sync - see
     *                                                                         issue #1649).
     */
    private function syncSourceGroupType(
        Collection $groups,
        string $type,
        string $selectedKey,
        array $currentSelected,
        Playlist $playlist,
    ): array {
        $playlistId = $playlist->id;
        $categoryIds = $groups->pluck('category_id')->filter(fn ($id) => $id !== null)->unique();
        $currentNames = $groups->pluck('category_name');

        // Names known before this sync, captured ahead of the prune: a category the
        // provider re-issued under a new category_id loses its row to the prune, and
        // must not then count as "new" and be re-appended to auto-include bouquets
        // (undoing a user's manual removal on every such sync).
        $namesBeforeSync = SourceGroup::where('playlist_id', $playlistId)
            ->where('type', $type)
            ->pluck('name')
            ->flip();

        // Prune stale rows *before* rename/upsert runs, not after. Doing this first frees up
        // any name a doomed row is squatting on, so a genuine rename below can claim it directly
        // instead of hitting a same-run name collision (issue #1530: a renamed category colliding
        // with a stale row's old name left the stale row behind forever - see the conflict branch below).
        // Guard against wiping everything if the provider temporarily returns an empty response.
        if ($groups->isNotEmpty()) {
            SourceGroup::where('playlist_id', $playlistId)
                ->where('type', $type)
                ->where(function ($query) use ($categoryIds, $currentNames) {
                    $query->where(function ($q) use ($categoryIds) {
                        // Rows tracked by source_group_id that are no longer in the feed.
                        $q->whereNotNull('source_group_id')
                            ->whereNotIn('source_group_id', $categoryIds);
                    })->orWhere(function ($q) use ($currentNames) {
                        // Legacy null-id rows whose name no longer appears in the feed.
                        $q->whereNull('source_group_id')
                            ->whereNotIn('name', $currentNames);
                    });
                })
                ->delete();
        }

        $existingBySourceId = $categoryIds->isNotEmpty()
            ? SourceGroup::where('playlist_id', $playlistId)
                ->where('type', $type)
                ->whereIn('source_group_id', $categoryIds)
                ->get()
                ->keyBy('source_group_id')
            : collect();

        // Pre-load name→row pairs (id + source_group_id) so rename-collision checks are O(1)
        // instead of one EXISTS query per rename, and so we can tell apart the two kinds of
        // name collision below.
        $nameIndex = SourceGroup::where('playlist_id', $playlistId)
            ->where('type', $type)
            ->get(['id', 'name', 'source_group_id'])
            ->keyBy('name');

        $renames = [];
        $conflictedCategoryIds = [];
        $groups->each(function ($group) use ($existingBySourceId, &$nameIndex, &$renames, &$conflictedCategoryIds) {
            $categoryId = $group['category_id'] ?? null;
            if ($categoryId === null) {
                return;
            }
            $existing = $existingBySourceId->get($categoryId);
            if ($existing && $existing->name !== $group['category_name']) {
                $conflict = $nameIndex->get($group['category_name']);
                if ($conflict !== null && $conflict->id !== $existing->id) {
                    // The early prune above only clears rows the feed no longer references, so
                    // any row still standing is either currently valid (non-null source_group_id,
                    // guaranteed present in $categoryIds) or a legacy null-id row.
                    if ($conflict->source_group_id === null) {
                        // Legacy row is being absorbed by this rename: the id-tracked row under
                        // the old name is superseded and, left alone, would become an orphaned
                        // duplicate sharing this category's source_group_id forever (issue #1530,
                        // since its own source_group_id would still be in $categoryIds every run).
                        // Delete it and let the upsert below claim the name onto the legacy row.
                        $oldName = $existing->name;
                        $existing->delete();
                        $renames[$oldName] = $group['category_name'];
                        $nameIndex->forget($oldName);

                        return;
                    }

                    // A different, still-current category already owns the target name - a
                    // genuine same-run collision the provider itself created. Skip the rename
                    // AND skip upserting this category this run, rather than letting the upsert
                    // silently steal source_group_id from the row that legitimately owns the name.
                    $conflictedCategoryIds[] = $categoryId;

                    return;
                }
                $renames[$existing->name] = $group['category_name'];
                // Keep $nameIndex current so subsequent iterations see this rename,
                // preventing a second category from targeting the same name and
                // hitting the DB unique constraint on (name, playlist_id, type).
                $nameIndex->put($group['category_name'], $existing);
                $nameIndex->forget($existing->name);
                $existing->update(['name' => $group['category_name']]);
            }
        });

        if (! empty($renames)) {
            $currentSelected = array_values(
                array_map(fn ($name) => $renames[$name] ?? $name, $currentSelected)
            );
            $importPrefs = $playlist->import_prefs;
            $playlist->update(['import_prefs' => array_merge($importPrefs, [$selectedKey => $currentSelected])]);
            $playlist->refresh();

            // Bouquets and alias manual filters store the same provider-stable
            // names as import_prefs and go just as stale on a rename (issue #1391).
            Bouquet::applyProviderRenames($playlistId, $type, $renames);
            PlaylistAlias::applyProviderGroupRenames($playlistId, $type, $renames);
        }

        foreach ($groups->chunk(50) as $chunk) {
            $rows = collect($chunk)
                ->filter(fn ($item) => ($item['category_id'] ?? null) !== null)
                ->reject(fn ($item) => in_array($item['category_id'], $conflictedCategoryIds, true))
                ->unique(fn ($item) => $item['category_name'].$playlistId.$type)
                ->map(fn ($item) => [
                    'name' => $item['category_name'],
                    'playlist_id' => $playlistId,
                    'source_group_id' => $item['category_id'],
                    'type' => $type,
                ])
                ->values()
                ->toArray();

            if (! empty($rows)) {
                SourceGroup::upsert(
                    $rows,
                    uniqueBy: ['name', 'playlist_id', 'type'],
                    update: ['source_group_id']
                );
            }
        }

        $newNames = $groups->pluck('category_name')
            ->unique()
            ->reject(fn ($name) => $name === null || $nameIndex->has($name) || $namesBeforeSync->has($name))
            ->values()
            ->all();
        Bouquet::appendNewGroupNames($playlistId, $type, $newNames);

        return [$currentSelected, $groups->unique('category_name')->keyBy('category_name'), $renames];
    }

    /**
     * Rewrite a provider-name rename map (old name => new name, from
     * syncSourceGroupType()) onto the enabled-groups snapshots built in the
     * constructor, so a group renamed by the provider during this same sync
     * still matches when deciding whether its new channels auto-enable
     * (issue #1649 - without this, an already-enabled group that the
     * provider happened to rename this run would silently stop matching its
     * own new channels for the rest of this sync).
     *
     * @param  array<string, string>  $renames
     * @param  'live'|'vod'  $type
     */
    private function applyRenamesToEnabledGroupSnapshot(array $renames, string $type): void
    {
        if (empty($renames)) {
            return;
        }

        $rename = fn ($name) => $renames[$name] ?? $name;

        $this->enabledGroups = $this->enabledGroups->map($rename);

        if ($type === 'live') {
            $this->enabledLiveGroups = $this->enabledLiveGroups->map($rename);
        } else {
            $this->enabledVodGroups = $this->enabledVodGroups->map($rename);
        }
    }

    /**
     * Assign source_id via collision-relative hashing.
     *
     * M3U channels carry a raw `source_key` (title + name + group). A key that occurs only
     * once gets the base md5 hash. For a key that collides (several entries share the same
     * title/name/group), each entry's own tvg-id - when the feed provides one - is folded into
     * the hash instead of the entry's position in the file, so a reorder-only reimport can't
     * swap which row a duplicate-named entry's URL/config lands on. Entries with no tvg-id
     * fall back to the :dup:N encounter-order numbering. Because the key includes the group,
     * duplicates can only occur within one group, so this only needs to span the group being
     * chunked. Channels without a `source_key` (Xtream) pass through with their existing
     * source_id.
     *
     * Those hashes are only used for entries that don't already own a row: when the existing
     * rows of a key are given, each entry keeps the row it was imported into (see
     * matchExistingSourceIds()). Otherwise rows hashed by an older scheme, or by this one
     * before a duplicate appeared or disappeared, would be replaced by new rows and lose
     * their enabled state, EPG mapping, numbers and custom playlist membership.
     *
     * @param  iterable<array{source_key: string, source_id: string, stream_id: ?string, url: ?string, is_vod: bool}>  $existingRows
     */
    public static function assignCollisionSourceIds(Enumerable $channels, iterable $existingRows = []): Enumerable
    {
        $items = $channels->all();

        $families = [];
        foreach ($items as $index => $item) {
            $sourceKey = (string) ($item['source_key'] ?? '');
            if ($sourceKey !== '') {
                $families[$sourceKey][] = $index;
            }
        }

        $rowsByFamily = [];
        foreach ($existingRows as $row) {
            if (isset($families[$row['source_key']])) {
                $rowsByFamily[$row['source_key']][] = $row;
            }
        }

        foreach ($families as $sourceKey => $indexes) {
            $entries = array_map(fn (int|string $index): array => $items[$index], $indexes);
            $sourceIds = self::freshCollisionSourceIds((string) $sourceKey, $entries);

            $rows = $rowsByFamily[$sourceKey] ?? [];
            $alreadyOwned = count($entries) === 1 && count($rows) === 1 && $rows[0]['source_id'] === $sourceIds[0];
            if ($rows !== [] && ! $alreadyOwned) {
                $sourceIds = self::matchExistingSourceIds((string) $sourceKey, $entries, $sourceIds, $rows);
            }

            foreach ($indexes as $position => $index) {
                $items[$index]['source_id'] = $sourceIds[$position];
            }
        }

        foreach (array_keys($items) as $index) {
            unset($items[$index]['source_key']);
        }

        return collect($items);
    }

    /**
     * The hashes a key's entries get when none of them owns a row yet (see
     * assignCollisionSourceIds()), in entry order.
     *
     * @param  list<array<string, mixed>>  $entries
     * @return list<string>
     */
    private static function freshCollisionSourceIds(string $sourceKey, array $entries): array
    {
        if (count($entries) === 1) {
            return [md5($sourceKey)];
        }

        $sourceIds = [];
        $ordinal = 0;
        $stableSeen = [];
        foreach ($entries as $entry) {
            $tvgId = (string) ($entry['stream_id'] ?? '');

            if ($tvgId !== '') {
                $compositeKey = $sourceKey.'|sid:'.$tvgId;
                $count = $stableSeen[$compositeKey] ?? 0;
                $sourceIds[] = $count === 0 ? md5($compositeKey) : md5($compositeKey.':dup:'.$count);
                $stableSeen[$compositeKey] = $count + 1;
            } else {
                $sourceIds[] = $ordinal === 0 ? md5($sourceKey) : md5($sourceKey.':dup:'.$ordinal);
                $ordinal++;
            }
        }

        return $sourceIds;
    }

    /**
     * Give each entry of a key the source_id of the existing row it was imported into, so
     * it keeps that row whatever hashing scheme created it. Rows are matched on the same
     * tvg-id and URL, then the same tvg-id, then the same URL, then the hash the entry would
     * get anyway, then in order where the tvg-ids don't say they differ. Entries left over
     * are new and take their fresh hash, moved past any id already in use.
     *
     * @param  list<array<string, mixed>>  $entries
     * @param  list<string>  $freshIds  freshCollisionSourceIds() for $entries
     * @param  list<array{source_id: string, stream_id: ?string, url: ?string, is_vod: bool}>  $rows
     * @return list<string>
     */
    private static function matchExistingSourceIds(string $sourceKey, array $entries, array $freshIds, array $rows): array
    {
        $tvgId = fn (array $value): string => (string) ($value['stream_id'] ?? '');
        $url = fn (array $value): string => (string) ($value['url'] ?? '');
        $isVod = fn (array $value): bool => (bool) ($value['is_vod'] ?? false);
        $typedSourceId = fn (string $sourceId, array $value): string => $sourceId.'|'.(int) $isVod($value);

        $passes = [
            fn (array $entry, array $row, int $position): bool => $tvgId($entry) !== '' && $tvgId($entry) === $tvgId($row) && $url($entry) === $url($row),
            fn (array $entry, array $row, int $position): bool => $tvgId($entry) !== '' && $tvgId($entry) === $tvgId($row),
            fn (array $entry, array $row, int $position): bool => $url($entry) !== '' && $url($entry) === $url($row),
            fn (array $entry, array $row, int $position): bool => $row['source_id'] === $freshIds[$position],
            fn (array $entry, array $row, int $position): bool => $tvgId($entry) === '' || $tvgId($row) === '' || $tvgId($entry) === $tvgId($row),
        ];

        $sourceIds = array_fill(0, count($entries), null);
        foreach ($passes as $matches) {
            foreach ($entries as $position => $entry) {
                if ($sourceIds[$position] !== null) {
                    continue;
                }
                foreach ($rows as $rowKey => $row) {
                    if ($isVod($entry) === $isVod($row) && $matches($entry, $row, $position)) {
                        $sourceIds[$position] = $row['source_id'];
                        unset($rows[$rowKey]);

                        break;
                    }
                }
            }
        }

        // Unmatched rows belong to entries the provider dropped; new entries must not take them over
        $taken = [];
        foreach ($entries as $position => $entry) {
            if ($sourceIds[$position] !== null) {
                $taken[$typedSourceId($sourceIds[$position], $entry)] = true;
            }
        }
        foreach ($rows as $row) {
            $taken[$typedSourceId($row['source_id'], $row)] = true;
        }

        foreach ($entries as $position => $entry) {
            if ($sourceIds[$position] !== null) {
                continue;
            }
            $sourceId = $freshIds[$position];
            for ($n = 1; isset($taken[$typedSourceId($sourceId, $entry)]); $n++) {
                $sourceId = md5($sourceKey.':dup:'.$n);
            }
            $sourceIds[$position] = $sourceId;
            $taken[$typedSourceId($sourceId, $entry)] = true;
        }

        return $sourceIds;
    }

    /**
     * The imported channels the entries of one M3U group may already own, for
     * assignCollisionSourceIds(): every channel in the group, plus channels of a
     * duplicate name the user moved out to another group (found by the ids that name
     * can hash to). Each carries the source_key the import builds (title + name + group).
     *
     * @return list<array{source_key: string, source_id: string, stream_id: ?string, url: ?string, is_vod: bool}>
     */
    private static function existingCollisionRows(int $playlistId, int $groupId, string $groupName, Enumerable $channels): array
    {
        $counts = $channels->pluck('source_key')->filter(fn ($sourceKey): bool => (string) $sourceKey !== '')->countBy()->all();

        $candidateIds = [];
        foreach ($counts as $sourceKey => $count) {
            if ($count < 2) {
                continue;
            }
            $candidateIds[md5((string) $sourceKey)] = true;
            for ($n = 1; $n <= $count + 5; $n++) {
                $candidateIds[md5($sourceKey.':dup:'.$n)] = true;
            }
        }
        foreach ($channels as $channel) {
            $sourceKey = (string) ($channel['source_key'] ?? '');
            $tvgId = (string) ($channel['stream_id'] ?? '');
            if ($tvgId === '' || ($counts[$sourceKey] ?? 0) < 2) {
                continue;
            }
            $candidateIds[md5($sourceKey.'|sid:'.$tvgId)] = true;
            $candidateIds[md5($sourceKey.'|sid:'.$tvgId.':dup:1')] = true;
        }

        $query = fn () => DB::table('channels')
            ->where('playlist_id', $playlistId)
            ->where('is_custom', false)
            ->whereNotNull('source_id')
            ->select(['source_id', 'title', 'name', 'stream_id', 'url', 'is_vod']);

        $rows = [];
        $collect = function (object $row) use (&$rows, $groupName): void {
            $rows[$row->source_id.'|'.(int) (bool) $row->is_vod] = [
                'source_key' => $row->title.$row->name.$groupName,
                'source_id' => $row->source_id,
                'stream_id' => $row->stream_id,
                'url' => $row->url,
                'is_vod' => (bool) $row->is_vod,
            ];
        };

        foreach ($query()->where('group_id', $groupId)->cursor() as $row) {
            $collect($row);
        }
        foreach (array_chunk(array_keys($candidateIds), 1000) as $ids) {
            foreach ($query()->whereIn('source_id', $ids)->get() as $row) {
                $collect($row);
            }
        }

        return array_values($rows);
    }

    /**
     * Prepare a chunk's upsert rows for channels the provider moved between categories.
     *
     * Xtream channels are keyed by stream_id, so a channel moved by the provider keeps its
     * row, and `group_id` is left out of the upsert so manual moves survive a sync.
     *
     * - Streams an earlier category already imported this run are dropped from the rows, so
     *   the first category listing a stream owns its row and `group_internal` names it.
     * - Any other existing row in a different group is moved here when that group is missing,
     *   soft-deleted, still the provider group it was last imported into, or a provider group
     *   of the other type (live vs VOD). A channel the user moved to another group fails that
     *   check and stays put.
     * - Rows are matched on the chunk's type as well as stream_id, since providers can reuse
     *   the same stream_id for a live stream and a movie.
     * - Nothing is moved into a blank category: it can't be told apart from a failed or
     *   partial category lookup, which would pull every channel into one group.
     *
     * @param  list<array<string, mixed>>  $rows
     * @return list<array<string, mixed>>
     */
    public static function applyProviderGroupMoves(
        int $playlistId,
        int $groupId,
        ?string $groupName,
        array $rows,
        string $batchNo,
    ): array {
        $sourceIds = array_values(array_filter(
            array_map(fn (array $row): string => (string) ($row['source_id'] ?? ''), $rows),
            fn (string $sourceId): bool => $sourceId !== '',
        ));
        if ($sourceIds === []) {
            return $rows;
        }

        // A chunk only ever holds one type, live or VOD
        $isVod = (bool) ($rows[0]['is_vod'] ?? false);

        $existing = Channel::query()
            ->leftJoin('groups', 'groups.id', '=', 'channels.group_id')
            ->where('channels.playlist_id', $playlistId)
            ->where('channels.is_custom', false)
            ->where('channels.is_vod', $isVod)
            ->whereIn('channels.source_id', $sourceIds)
            ->get([
                'channels.id',
                'channels.source_id',
                'channels.group_id',
                'channels.group_internal',
                'channels.import_batch_no',
                'groups.id as current_group_id',
                'groups.deleted_at as group_deleted_at',
                'groups.custom as group_custom',
                'groups.name_internal as group_name_internal',
                'groups.type as group_type',
            ]);

        $importedThisRun = $existing->where('import_batch_no', $batchNo)
            ->map(fn (Channel $channel): string => (string) $channel->source_id)
            ->all();
        if ($importedThisRun !== []) {
            $rows = array_values(array_filter(
                $rows,
                fn (array $row): bool => ! in_array((string) ($row['source_id'] ?? ''), $importedThisRun, true),
            ));
        }

        if (($rows[0]['group_internal'] ?? '') === '') {
            return $rows;
        }

        $movedIds = $existing
            ->filter(fn (Channel $channel): bool => $channel->import_batch_no !== $batchNo
                && $channel->group_id !== $groupId
                && ($channel->current_group_id === null
                    || $channel->group_deleted_at !== null
                    || (! $channel->group_custom && $channel->group_name_internal === $channel->group_internal)
                    || (! $channel->group_custom && $channel->group_type === ($isVod ? 'live' : 'vod'))))
            ->pluck('id');
        if ($movedIds->isNotEmpty()) {
            Channel::whereIn('id', $movedIds)->update([
                'group_id' => $groupId,
                'group' => $groupName,
            ]);
        }

        return $rows;
    }

    /**
     * Map each provider category_id to its 1-based position in the provider's category list.
     *
     * @param  Collection<int, array<string, mixed>>  $categories  Provider categories, in provider order.
     * @param  int  $offset  Added to every position (VOD groups follow the live range).
     * @return array<string, int>
     */
    private function providerCategoryPositions(Collection $categories, int $offset = 0): array
    {
        $positions = [];
        foreach ($categories->values() as $index => $category) {
            $categoryId = $category['category_id'] ?? null;
            if ($categoryId !== null) {
                $positions[(string) $categoryId] = $offset + $index + 1;
            }
        }

        return $positions;
    }

    /**
     * Resolve a group's sort_order when Group Auto Sort is enabled.
     *
     * Groups the provider lists keep the provider's category position. Any other group
     * (e.g. no stable category id) takes the next counter value after the provider range.
     *
     * @param  array<string, int>  $positions  Result of providerCategoryPositions().
     * @param  int|null  $groupOrder  Fallback counter; null when Group Auto Sort is off.
     */
    private function resolveGroupSortOrder(mixed $sourceGroupId, array $positions, ?int &$groupOrder): ?int
    {
        if ($groupOrder === null) {
            return null;
        }

        if ($sourceGroupId !== null && isset($positions[(string) $sourceGroupId])) {
            return $positions[(string) $sourceGroupId];
        }

        return $groupOrder++;
    }

    /**
     * Clear the `new` flag left over from the previous sync.
     *
     * Groups are created or restored (new = true) before this runs, and every group seen
     * this run already carries the current batch number, so those are left alone.
     */
    private function clearPreviousNewFlags(Playlist $playlist, string $batchNo): void
    {
        $playlist->groups()
            ->where('new', true)
            ->where(fn ($query) => $query->whereNull('import_batch_no')->orWhere('import_batch_no', '!=', $batchNo))
            ->update(['new' => false]);
        $playlist->channels()->where('new', true)->update(['new' => false]);
        $playlist->series()->where('new', true)->update(['new' => false]);
    }

    /**
     * Process the channel collection
     */
    private function processChannelCollection(
        LazyCollection $collection,
        Playlist $playlist,
        string $batchNo,
        int $userId,
        Carbon $start
    ) {
        // Get the playlist ID
        $playlistId = $playlist->id;

        // Update progress
        $playlist->update(['progress' => 15]);

        // Setup group sort, if Playlist Group Auto Sort is enabled
        $groupOrder = null;
        if ($playlist->auto_sort_groups) {
            $groupOrder = 1;
        }
        $autoSort = $playlist->auto_sort;

        // Determine if we should create the channels and groups in the database
        $preProcessing = $this->preprocess
            && count($this->selectedGroups) === 0
            && count($this->includedGroupPrefixes) === 0;

        // Process the collection
        $collection->groupBy('group')->chunk(10)->each(function (LazyCollection $grouped) use ($userId, $playlistId, $batchNo, $preProcessing, &$groupOrder, $autoSort) {
            $grouped->each(function ($channels, $groupName) use ($userId, $playlistId, $batchNo, $preProcessing, &$groupOrder, $autoSort) {
                // Add group and associated channels
                if (! $preProcessing) {
                    $group = Group::withTrashed()->where([
                        'name_internal' => $groupName ?? '',
                        'playlist_id' => $playlistId,
                        'user_id' => $userId,
                        'custom' => false,
                        'type' => 'live', // default to live type
                    ])->first();
                    if (! $group) {
                        $data = [
                            'name' => $groupName ?? '',
                            'name_internal' => $groupName ?? '',
                            'playlist_id' => $playlistId,
                            'user_id' => $userId,
                            'import_batch_no' => $batchNo,
                            'new' => true,
                            'type' => 'live', // default to live type
                        ];
                        if ($groupOrder !== null) {
                            $data['sort_order'] = $groupOrder++;
                        }
                        $group = Group::create($data);
                    } else {
                        $data = [
                            'import_batch_no' => $batchNo,
                            'new' => false,
                        ];
                        if ($group->trashed()) {
                            $group->restore();
                            $data['new'] = true; // if restoring, mark as new to trigger any new group logic in downstream processing
                        }
                        if ($groupOrder !== null) {
                            $data['sort_order'] = $groupOrder++;
                        }
                        $group->update($data);
                    }
                    // Hash before chunking so duplicate counters span the whole group,
                    // not just a single 50-item Job payload. The group's existing rows let
                    // duplicate-named entries keep the rows they were imported into.
                    $channels = self::assignCollisionSourceIds(
                        $channels,
                        self::existingCollisionRows($playlistId, $group->id, (string) $groupName, $channels),
                    );
                    $channels->chunk(50)->each(function ($chunk) use ($playlistId, $batchNo, $group, $autoSort) {
                        Job::create([
                            'title' => "Processing channel import for group: {$group->name}",
                            'batch_no' => $batchNo,
                            'payload' => $chunk->toArray(),
                            'variables' => [
                                'groupId' => $group->id,
                                'groupName' => $group->name,
                                'playlistId' => $playlistId,
                                'autoSort' => $autoSort,
                            ],
                        ]);
                    });
                }
            });
        });

        // Remove duplicate groups
        $groups = array_values(array_unique($this->groups));

        // If m3u parser set, check if any errors were logged
        if ($this->m3uParser) {
            $errors = $this->m3uParser->getParseErrors();
            if (count($errors) > 0) {
                Notification::make()
                    ->warning()
                    ->title('Error(s) detected during parsing')
                    ->body('While parsing the playlist, please check your notifications for details.')
                    ->broadcast($playlist->user);
                Notification::make()
                    ->warning()
                    ->title('Error(s) detected during parsing')
                    ->body('There were issues with the following lines, and they will not be imported due to formatting issues: '.implode('; ', $errors))
                    ->sendToDatabase($playlist->user);
            }
        }

        // Create the source groups
        // NOTE: Need to call **AFTER** the channel loop has been executed.
        //       If called before, the loop will not have run yet, and no groups will be created
        foreach (array_chunk($groups, 50) as $chunk) {
            SourceGroup::upsert(
                collect($chunk)->map(function ($groupName) use ($playlistId) {
                    return [
                        'name' => $groupName,
                        'playlist_id' => $playlistId,
                        'type' => 'live',
                    ];
                })->toArray(),
                uniqueBy: ['name', 'playlist_id', 'type'],
                update: []
            );
        }

        // Check if preprocessing, and no prefixes or groups selected yet
        if ($preProcessing) {
            // Flag as complete and notify user
            $completedIn = $start->diffInSeconds(now());
            $completedInRounded = round($completedIn, 2);
            $playlist->update([
                'status' => Status::Completed,
                'channels' => 0, // not using...
                'synced' => now(),
                'errors' => null,
                'sync_time' => $completedIn,
                'progress' => 100,
                'processing' => [
                    ...$playlist->processing ?? [],
                    'live_processing' => false,
                    'vod_processing' => false,
                ],
            ]);

            // Send notification
            $message = "\"{$playlist->name}\" has been preprocessed successfully. You can now select the groups you would like to import and process the playlist again to import your selected groups. Preprocessing completed in {$completedInRounded} seconds.";
            Notification::make()
                ->success()
                ->title('Playlist Preprocessing Completed')
                ->body($message)
                ->broadcast($playlist->user);
            Notification::make()
                ->success()
                ->title('Playlist Preprocessing Completed')
                ->body($message)
                ->sendToDatabase($playlist->user);

            return;
        }

        // Flag any previously marked new items as not new, so only genuinely
        // new channels (inserted, not updated) carry new=true after this run.
        $this->clearPreviousNewFlags($playlist, $batchNo);

        // Create the jobs array
        $jobs = [];

        // Check if we need to create a backup first (don't include first time syncs)
        if (! $this->isNew && $playlist->backup_before_sync) {
            $jobs[] = new CreateBackup(includeFiles: false);
        }

        // Get the jobs for the batch
        $jobsWhere = [
            ['batch_no', '=', $batchNo],
            ['variables', '!=', null],
        ];
        $batchCount = Job::where($jobsWhere)->count();
        $jobsBatch = Job::where($jobsWhere)->select('id')->cursor();
        $jobsBatch->chunk(100)->each(function ($chunk) use (&$jobs, $batchCount) {
            $jobs[] = new ProcessM3uImportChunk($chunk->pluck('id')->toArray(), $batchCount);
        });

        // Last job in the batch
        $jobs[] = new ProcessM3uImportComplete(
            userId: $userId,
            playlistId: $playlistId,
            batchNo: $batchNo,
            start: $start,
            maxHit: $this->maxItemsHit,
            isNew: $this->isNew,
            syncRunId: $this->syncRunId,
        );

        // Start the chain!
        // NOTE: see comment on the other Bus::chain catch — capture scalars only,
        // never $this, or closure serialization will OOM the worker.
        self::dispatchImportChain($playlist, $jobs, $this->syncRunId, $this->syncResetGuard());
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
     * The series discovery jobs of an Xtream import, one per category to import.
     *
     * @param  list<array{category_id: mixed, category_name: mixed, auto_enable: bool}>  $categories
     * @return list<ProcessM3uImportSeriesChunk>
     */
    public static function seriesChunkJobs(array $categories, int $playlistId, string $batchNo): array
    {
        $count = count($categories);

        return array_map(fn (array $category, int $index) => new ProcessM3uImportSeriesChunk(
            [
                'categoryId' => $category['category_id'],
                'categoryName' => $category['category_name'],
                'playlistId' => $playlistId,
            ],
            $count,
            $batchNo,
            $index,
            $category['auto_enable'],
        ), $categories, array_keys($categories));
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

    /**
     * Apply the playlist's URL find & replace rules, in order, to a single provider stream URL.
     */
    private function applyUrlFindReplaceRules(?string $url): ?string
    {
        if (! $url || $this->urlFindReplaceRules->isEmpty()) {
            return $url;
        }

        foreach ($this->urlFindReplaceRules as $rule) {
            $find = $rule['find'];
            $replace = $rule['replace_with'] ?? '';

            if ($rule['use_regex'] ?? false) {
                // Escape existing delimiters in user input
                $delimiter = '/';
                $pattern = str_replace($delimiter, '\\'.$delimiter, $find);
                $finalPattern = $delimiter.$pattern.$delimiter.'ui';

                $newUrl = @preg_replace($finalPattern, $replace, $url);
                if ($newUrl !== null) {
                    $url = $newUrl;
                }
            } else {
                $url = str_ireplace($find, $replace, $url);
            }
        }

        return $url;
    }

    /**
     * Determine if the channel should be included
     *
     * @param  string  $groupName
     */
    private function shouldIncludeChannel($groupName): bool
    {
        // Check if group is selected...
        if (in_array(
            $groupName,
            $this->selectedGroups
        )) {
            // Group selected directly
            return true;
        } else {
            // ...if group not selected, check if group starts with any of the included prefixes
            // (only check if the group isn't directly included already)
            foreach ($this->includedGroupPrefixes as $pattern) {
                if ($this->useRegex) {
                    // Escape existing delimiters in user input
                    $delimiter = '/';
                    $escapedPattern = str_replace($delimiter, '\\'.$delimiter, $pattern);
                    $finalPattern = $delimiter.$escapedPattern.$delimiter.'u';
                    if (preg_match($finalPattern, $groupName)) {
                        return true;
                    }
                } else {
                    // Use simple string prefix matching
                    if (str_starts_with($groupName, $pattern)) {
                        return true;
                    }
                }
            }
        }

        return false;
    }

    /**
     * Determine if the VOD channel should be included
     *
     * @param  string  $groupName
     */
    private function shouldIncludeVod($groupName): bool
    {
        // Check if group is selected...
        if (in_array(
            $groupName,
            $this->selectedVodGroups
        )) {
            // Group selected directly
            return true;
        } else {
            // ...if group not selected, check if group starts with any of the included prefixes
            // (only check if the group isn't directly included already)
            foreach ($this->includedVodGroupPrefixes as $pattern) {
                if ($this->useRegex) {
                    // Escape existing delimiters in user input
                    $delimiter = '/';
                    $escapedPattern = str_replace($delimiter, '\\'.$delimiter, $pattern);
                    $finalPattern = $delimiter.$escapedPattern.$delimiter.'u';
                    if (preg_match($finalPattern, $groupName)) {
                        return true;
                    }
                } else {
                    // Use simple string prefix matching
                    if (str_starts_with($groupName, $pattern)) {
                        return true;
                    }
                }
            }
        }

        return false;
    }

    /**
     * Determine if the Series should be included
     *
     * @param  string  $categoryName
     */
    private function shouldIncludeSeries($categoryName): bool
    {
        // Check if category is selected...
        if (in_array(
            $categoryName,
            $this->selectedCategories
        )) {
            // Category selected directly
            return true;
        } else {
            // ...if category not selected, check if category starts with any of the included prefixes
            // (only check if the category isn't directly included already)
            foreach ($this->includedCategoryPrefixes as $pattern) {
                if ($this->useRegex) {
                    // Escape existing delimiters in user input
                    $delimiter = '/';
                    $escapedPattern = str_replace($delimiter, '\\'.$delimiter, $pattern);
                    $finalPattern = $delimiter.$escapedPattern.$delimiter.'u';
                    if (preg_match($finalPattern, $categoryName)) {
                        return true;
                    }
                } else {
                    // Use simple string prefix matching
                    if (str_starts_with($categoryName, $pattern)) {
                        return true;
                    }
                }
            }
        }

        return false;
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
