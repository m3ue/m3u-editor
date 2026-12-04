<?php

namespace App\Providers;

use App\AI\PatchedAiManager;
use App\Console\Commands\NetworkBroadcastEnsure;
use App\Console\Commands\NetworkBroadcastHeal;
use App\Enums\Status;
use App\Events\EpgCreated;
use App\Events\EpgDeleted;
use App\Events\EpgUpdated;
use App\Events\PlaylistCreated;
use App\Events\PlaylistDeleted;
use App\Events\PlaylistUpdated;
use App\Filament\Support\LazyPanelRegistry;
use App\Http\Middleware\EnsureUserCanUseCopilot;
use App\Jobs\ProcessChannelScrubber;
use App\Jobs\SyncMediaServer;
use App\Livewire\BackupDestinationListRecords;
use App\Livewire\CopilotChat;
use App\Livewire\TmdbSearch;
use App\Models\Bouquet;
use App\Models\Channel;
use App\Models\ChannelFailover;
use App\Models\ChannelScrubber;
use App\Models\CustomPlaylist;
use App\Models\Epg;
use App\Models\EpgMap;
use App\Models\Group;
use App\Models\MediaServerIntegration;
use App\Models\MergedPlaylist;
use App\Models\Network;
use App\Models\Playlist;
use App\Models\PlaylistAlias;
use App\Models\PlaylistViewer;
use App\Models\StreamFileSetting;
use App\Models\StreamProfile;
use App\Models\User;
use App\Notifications\Notification as AppNotification;
use App\Services\AlertService;
use App\Services\DateFormatService;
use App\Services\EpgCacheService;
use App\Services\GitInfoService;
use App\Services\NetworkBroadcastService;
use App\Services\NetworkChannelSyncService;
use App\Services\OptionalQueueSupervisors;
use App\Services\PlaylistService;
use App\Services\ProxyService;
use App\Services\SortService;
use App\Services\TagRenamePropagationService;
use App\Settings\GeneralSettings;
use App\Support\ApiDocs\DocumentDvrAuthenticationErrors;
use App\Support\ApiDocs\DocumentXtreamApiResponses;
use App\Support\ApiDocs\MergeSameStatusResponses;
use App\Support\ApiDocs\PruneUnreferencedSchemas;
use App\Support\CopilotProvider;
use Dedoc\Scramble\Scramble;
use Dedoc\Scramble\Support\Generator\OpenApi;
use Dedoc\Scramble\Support\Generator\SecurityScheme;
use Exception;
use Filament\Forms\Components\Field;
use Filament\Forms\Components\FileUpload;
use Filament\Infolists\Components\ImageEntry;
use Filament\Notifications\Notification as FilamentNotification;
use Filament\PanelRegistry;
use Filament\Schemas\Components\Fieldset;
use Filament\Schemas\Components\Grid;
use Filament\Schemas\Components\Section;
use Filament\Support\Facades\FilamentView;
use Filament\Tables\Columns\ImageColumn;
use Filament\Tables\Table;
use Filament\View\PanelsRenderHook;
use Illuminate\Cache\RateLimiting\Limit;
use Illuminate\Console\Events\CommandStarting;
use Illuminate\Database\Eloquent\Model;
use Illuminate\Database\Eloquent\Relations\Relation;
use Illuminate\Database\Schema\Blueprint;
use Illuminate\Http\Request;
use Illuminate\Queue\Events\JobProcessed;
use Illuminate\Queue\Events\JobProcessing;
use Illuminate\Queue\Events\Looping;
use Illuminate\Routing\Route;
use Illuminate\Support\Facades\DB;
use Illuminate\Support\Facades\Event;
use Illuminate\Support\Facades\File;
use Illuminate\Support\Facades\Gate;
use Illuminate\Support\Facades\Log;
use Illuminate\Support\Facades\RateLimiter;
use Illuminate\Support\Facades\Schema;
use Illuminate\Support\Facades\Storage;
use Illuminate\Support\Facades\URL;
use Illuminate\Support\ServiceProvider;
use Illuminate\Support\Str;
use InvalidArgumentException;
use Laravel\Ai\AiManager;
use Livewire\Livewire;
use PDO;
use SocialiteProviders\Manager\SocialiteWasCalled;
use SocialiteProviders\OIDC\OIDCExtendSocialite;
use Spatie\Tags\Tag;
use Throwable;

class AppServiceProvider extends ServiceProvider
{
    /**
     * Register any application services.
     */
    public function register(): void
    {
        $this->app->bind(FilamentNotification::class, AppNotification::class);

        // Override the Laravel AI manager so Gemini tools with no required
        // parameters omit `required` instead of sending an empty array, which
        // Gemini rejects with a 400 INVALID_ARGUMENT error.
        $this->app->scoped(AiManager::class, fn ($app) => new PatchedAiManager($app));

        $this->app->singleton(GitInfoService::class);

        // Replaces Filament's registry (bound by FilamentServiceProvider, which registers
        // before app providers) so Horizon, Reverb and the scheduler build panels on first
        // use instead of at boot. See LazyPanelRegistry.
        $this->app->singleton(PanelRegistry::class, fn ($app): LazyPanelRegistry => new LazyPanelRegistry(
            LazyPanelRegistry::shouldDeferPanels($app),
        ));

        // Detect HTTPS before any provider boot() runs, so package providers
        // calling asset() during their boot() get the correct scheme. We can't
        // rely on TrustProxies middleware here, since it runs after all
        // providers have booted.
        $this->app->booting(function () {
            if (! $this->app->runningInConsole()) {
                $this->configureDynamicHttpsDetection();
            }
        });

        // Register Artisan commands for HLS maintenance
        if ($this->app->runningInConsole()) {
            // Ensure command class file is loaded in environments without composer dump-autoload
            $ensurePath = __DIR__.'/../Console/Commands/NetworkBroadcastEnsure.php';
            if (file_exists($ensurePath)) {
                require_once $ensurePath;
            }

            $this->commands([
                NetworkBroadcastHeal::class,
                NetworkBroadcastEnsure::class,
            ]);
        }
    }

    /**
     * Bootstrap any application services.
     */
    public function boot(): void
    {
        // Disable mass assignment protection (security handled by Filament)
        Model::unguard();

        // Short morph aliases for playlist types used in tv_notifications
        Relation::morphMap([
            'playlist' => Playlist::class,
            'merged_playlist' => MergedPlaylist::class,
            'custom_playlist' => CustomPlaylist::class,
            'alias' => PlaylistAlias::class,
        ]);

        // App URL generation based on context
        if (app()->runningInConsole()) {
            // When running in console (e.g. queued jobs, Artisan commands), there is
            // no HTTP request context for URL generation. Force the root URL,
            // including the configured port, so route()/url() use the correct base.
            $this->configureConsoleBaseUrl();
        }
        // Note: HTTP scheme detection is handled via booting() callback in register()
        // so that package providers calling asset() during boot() get the correct scheme.

        // Setup the middleware
        $this->setupMiddleware();

        // Configure PDO open flags for SQLite connections (PHP 8.4 compat)
        $this->configureSqliteOpenFlags();

        // Set WAL mode on SQLite connections
        $this->setWalModeOnSqlite();

        // Setup the gates
        $this->setupGates();

        // Register the model event listeners
        $this->registerModelEventListeners();

        // Register the Filament hooks
        $this->registerFilamentHooks();

        // Configure Filament v4 to preserve v3 behavior
        $this->configureFilamentV3Compatibility();

        // Configure global Filament defaults (reorderable columns, etc.)
        $this->configureFilamentGlobalDefaults();

        // Setup the API
        $this->setupApi();

        // Setup the services
        $this->setupServices();

        // Apply user-defined timezone (when TZ env var is not set)
        $this->applyTimezoneFromSettings();

        // Queue workers (Horizon) boot the application once and stay alive
        // for days, so a timezone change made in Preferences after a worker
        // started would otherwise never be picked up by that worker. Re-apply
        // it before every job so queued jobs (e.g. CreateBackup, whose
        // filename is generated from the current timezone) stay in sync with
        // what's configured, without requiring a worker restart.
        Event::listen(JobProcessing::class, function (): void {
            $this->applyTimezoneFromSettings();
        });

        // Keep an alert delivery job (Telegram, email, Discord, Slack) that
        // fails from raising another alert. The worker reports each failed
        // attempt as an error log after the job's own events have fired, so
        // the flag is only cleared on success or on the worker's next loop.
        Event::listen(JobProcessing::class, function (JobProcessing $event): void {
            AlertService::trackRunningJob($event->job->resolveName());
        });
        Event::listen([JobProcessed::class, Looping::class], function (): void {
            AlertService::trackRunningJob(null);
        });

        // Leave out the Horizon supervisors of optional features nobody uses yet; a
        // scheduled check starts them once the feature is used. See OptionalQueueSupervisors.
        Event::listen(CommandStarting::class, function (CommandStarting $event): void {
            if ($event->command === 'horizon') {
                app(OptionalQueueSupervisors::class)->leaveOutUnusedSupervisors();
            }
        });

        // Inject Copilot API key from settings into the Laravel AI config
        $this->applyCopilotApiKeyFromSettings();

        // Register the OIDC Socialite driver (when enabled)
        $this->registerOidcProvider();

        // Livewire components
        $this->registerLivewireComponents();

        // Override the public storage URL at runtime so it always reflects the
        // actual request scheme/host, even when the config is cached via
        // `php artisan optimize`. This fixes 404s when the app is accessed via a
        // TLD/reverse proxy that differs from APP_URL.
        if (! app()->runningInConsole()) {
            config(['filesystems.disks.public.url' => url('/storage')]);
        }
    }

    /**
     * Configure dynamic HTTPS detection based on actual request headers.
     *
     * This allows the application to work correctly when accessed via both
     * HTTP and HTTPS, especially when behind a reverse proxy with SSL termination.
     *
     * The detection logic:
     * 1. Check reverse proxy headers (X-Forwarded-Proto, X-Forwarded-Scheme, etc.)
     * 2. If HTTPS detected via headers → force HTTPS for asset URLs
     * 3. If HTTP detected or no reverse proxy → use HTTP for asset URLs
     *
     * This prevents mixed content blocking when:
     * - APP_URL=https://domain.com but accessed via http://domain.com
     * - APP_URL=http://domain.com but accessed via https://domain.com
     */
    private function configureDynamicHttpsDetection(): void
    {
        $this->trustForwardedHostHeaders();

        // Detect HTTPS from reverse proxy headers
        $isHttps = $this->detectHttpsFromHeaders();

        if ($isHttps) {
            // Force HTTPS scheme for all generated URLs (assets, routes, etc.)
            URL::forceScheme('https');

            // Set HTTPS server variable for Laravel to recognize HTTPS context
            request()->server->set('HTTPS', 'on');
        } else {
            // Force HTTP scheme for all generated URLs
            URL::forceScheme('http');

            // Ensure HTTPS server variable is off
            request()->server->set('HTTPS', 'off');
        }
    }

    /**
     * Build generated URLs from a reverse proxy's X-Forwarded-Host, -Port and -Prefix headers.
     *
     * The `trustProxies` middleware can't do this: the URL generator caches its root while the
     * app boots, before any middleware runs. The client IP headers (X-Forwarded-For) stay
     * untrusted, so a client can't spoof its address past the rate limits, and the scheme
     * comes from detectHttpsFromHeaders().
     */
    private function trustForwardedHostHeaders(): void
    {
        $remoteAddress = request()->server->get('REMOTE_ADDR');
        if (! is_string($remoteAddress) || $remoteAddress === '') {
            return;
        }

        Request::setTrustedProxies(
            [$remoteAddress],
            Request::HEADER_X_FORWARDED_HOST | Request::HEADER_X_FORWARDED_PORT | Request::HEADER_X_FORWARDED_PREFIX,
        );
    }

    /**
     * Configure a sensible base URL for console/CLI contexts where there is
     * no incoming HTTP request. This ensures that route() and url() include
     * the correct host and port when generating absolute URLs (e.g. for
     * SchedulesDirect artwork proxies written into EPG files).
     */
    private function configureConsoleBaseUrl(): void
    {
        $baseUrl = rtrim((string) config('app.url'), '/');
        if ($baseUrl === '') {
            return;
        }

        $configuredPort = config('app.port');
        $hasPortInUrl = parse_url($baseUrl, PHP_URL_PORT) !== null;
        $scheme = parse_url($baseUrl, PHP_URL_SCHEME);

        // Only append the port for HTTP URLs. HTTPS URLs are assumed to be
        // behind a reverse proxy terminating TLS at port 443, so appending
        // APP_PORT would produce incorrect external URLs (e.g. https://host:36400).
        // This mirrors the guard in PlaylistService::getBaseUrl().
        if ($configuredPort && ! $hasPortInUrl && $scheme !== 'https') {
            $baseUrl .= ':'.$configuredPort;
        }

        URL::forceRootUrl($baseUrl);
    }

    /**
     * Detect if the current request is HTTPS based on reverse proxy headers.
     *
     * Supports all major reverse proxies:
     * - NGINX, Caddy, Traefik, Apache (X-Forwarded-Proto)
     * - NGINX Proxy Manager (X-Forwarded-Scheme)
     * - Cloudflare, AWS ELB (X-Forwarded-Ssl)
     * - Microsoft IIS, Azure (Front-End-Https)
     * - RFC 7239 compliant proxies (Forwarded header)
     *
     * @return bool True if HTTPS detected, false otherwise
     */
    private function detectHttpsFromHeaders(): bool
    {
        $request = request();

        // Check X-Forwarded-Proto header (most common)
        $forwardedProto = $request->header('X-Forwarded-Proto');
        if ($forwardedProto && strtolower($forwardedProto) === 'https') {
            return true;
        }

        // Check X-Forwarded-Scheme header (NGINX Proxy Manager)
        $forwardedScheme = $request->header('X-Forwarded-Scheme');
        if ($forwardedScheme && strtolower($forwardedScheme) === 'https') {
            return true;
        }

        // Check X-Forwarded-Ssl header (Cloudflare, AWS ELB)
        $forwardedSsl = $request->header('X-Forwarded-Ssl');
        if ($forwardedSsl && strtolower($forwardedSsl) === 'on') {
            return true;
        }

        // Check Front-End-Https header (Microsoft IIS, Azure)
        $frontEndHttps = $request->header('Front-End-Https');
        if ($frontEndHttps && strtolower($frontEndHttps) === 'on') {
            return true;
        }

        // Check Forwarded header (RFC 7239 standard)
        $forwarded = $request->header('Forwarded');
        if ($forwarded && str_contains(strtolower($forwarded), 'proto=https')) {
            return true;
        }

        // Check X-Forwarded-Port header (port 443 = HTTPS)
        $forwardedPort = $request->header('X-Forwarded-Port');
        if ($forwardedPort && $forwardedPort === '443') {
            return true;
        }

        // No HTTPS detected from headers
        return false;
    }

    /**
     * Setup the middleware.
     */
    private function setupMiddleware(): void
    {
        // API rate limiter (for general API routes)
        RateLimiter::for('api', function (Request $request) {
            return Limit::perMinute(60)->by(optional($request->user())->id ?: $request->ip());
        });

        // Plugin API endpoints: keyed by client IP only. Not by submitted username (a client
        // could spread guesses across logins) and not by plugin id (logins are checked before
        // the plugin is looked up, so any id in the URL would buy a fresh allowance).
        RateLimiter::for('plugin-api', function (Request $request) {
            return Limit::perMinute(max(1, (int) config('plugins.api.rate_limit_per_minute', 120)))
                ->by('plugin-api|'.$request->ip());
        });

        // Named separately as well as keyed by route class: even callbacks from
        // the same proxy IP/token cannot consume another callback's allowance.
        foreach (['resolver', 'webhook', 'broadcast', 'dvr'] as $callback) {
            RateLimiter::for('m3u-proxy-callback-'.$callback, function (Request $request) use ($callback) {
                $configured = config('proxy.callback_rate_limits.'.$callback, 120);
                $limit = is_int($configured) || is_string($configured)
                    ? filter_var($configured, FILTER_VALIDATE_INT, [
                        'options' => ['min_range' => 1, 'max_range' => 60000],
                    ])
                    : false;

                return Limit::perMinute($limit === false ? 120 : $limit)
                    ->by($callback.'|'.$request->route()->getDomain().'|'.$request->ip());
            });
        }

        // Note: Proxy rate limiting is handled by ProxyRateLimitMiddleware for better performance

        // Gate the copilot stream endpoint behind the use_ai_copilot permission.
        // Runs after all routes are registered so the vendor route exists.
        $this->app->booted(function () {
            $route = app('router')->getRoutes()->getByName('filament-copilot.stream');
            $route?->middleware(EnsureUserCanUseCopilot::class);
        });
    }

    /**
     * Apply the correct PDO open-flag constants for SQLite connections.
     *
     * PHP 8.4 moved the SQLite-specific PDO constants from the global PDO class
     * into the Pdo\Sqlite sub-class. This method detects which set is available
     * and writes the resolved values into the runtime config so that database.php
     * can remain a clean, expression-free array.
     */
    private function configureSqliteOpenFlags(): void
    {
        $openFlagsAttr = defined('Pdo\\Sqlite::ATTR_OPEN_FLAGS')
            ? constant('Pdo\\Sqlite::ATTR_OPEN_FLAGS')
            : PDO::SQLITE_ATTR_OPEN_FLAGS;

        $openMode = (defined('Pdo\\Sqlite::OPEN_READWRITE')
            ? constant('Pdo\\Sqlite::OPEN_READWRITE')
            : PDO::SQLITE_OPEN_READWRITE)
            | (defined('Pdo\\Sqlite::OPEN_CREATE')
                ? constant('Pdo\\Sqlite::OPEN_CREATE')
                : PDO::SQLITE_OPEN_CREATE);

        foreach (['sqlite', 'jobs'] as $connection) {
            $options = config("database.connections.{$connection}.options", []);
            $options[$openFlagsAttr] = $openMode;
            config(["database.connections.{$connection}.options" => $options]);
        }
    }

    /**
     * Set WAL mode on SQLite connections.
     */
    private function setWalModeOnSqlite(): void
    {
        // Don't kill the app if the database hasn't been created.
        try {
            foreach (['sqlite', 'jobs'] as $connection) {
                // Check if the file exists
                if (File::exists(database_path($connection.'.sqlite')) === false) {
                    continue;
                }

                // For the jobs database, ensure the schema exists
                // This handles cases where the jobs.sqlite file gets deleted/corrupted
                // since migrations are tracked in the main database.sqlite
                if ($connection === 'jobs') {
                    $this->ensureJobsTableExists();
                }

                // Set SQLite pragmas
                DB::connection($connection)
                    ->statement('
                        PRAGMA synchronous = NORMAL;
                        PRAGMA mmap_size = 134217728; -- 128 megabytes
                        PRAGMA cache_size = 1000000000;
                        PRAGMA foreign_keys = true;
                        PRAGMA busy_timeout = 5000;
                        PRAGMA temp_store = memory;
                        PRAGMA auto_vacuum = incremental;
                        PRAGMA incremental_vacuum;
                    ');
            }
        } catch (Throwable $throwable) {
            // Log the error
            Log::error('Error setting SQLite pragmas: '.$throwable->getMessage());
        }
    }

    /**
     * Ensure the jobs table exists in the jobs database.
     *
     * This is necessary because the jobs.sqlite database is separate from the main
     * database, but migrations are tracked in the main database. If the jobs.sqlite
     * file gets deleted or corrupted, the migration won't run again automatically.
     *
     * This method creates the table schema directly if it doesn't exist, ensuring
     * the application can always write to the jobs table.
     */
    private function ensureJobsTableExists(): void
    {
        try {
            $connection = Schema::connection('jobs');
            $hasTable = $connection->hasTable('jobs');

            // If the table exists, verify it has the correct schema.
            // The Laravel default queue migration (0001_01_01_000002) can create a
            // wrong-schema 'jobs' table when `php artisan migrate --database=jobs`
            // runs. Detect this by checking for our custom 'title' column.
            if ($hasTable && ! $connection->hasColumn('jobs', 'title')) {
                Log::warning('Jobs table has wrong schema (missing "title" column), recreating with correct schema');
                $connection->dropIfExists('jobs');
                $hasTable = false;
            }

            if (! $hasTable) {
                $connection->create('jobs', function (Blueprint $table) {
                    $table->id();
                    $table->string('title');
                    $table->string('batch_no');
                    $table->longText('payload');
                    $table->json('variables')->nullable();
                    $table->timestamps();
                });

                Log::info('Created jobs table in jobs.sqlite database');
            }
        } catch (Throwable $e) {
            Log::error('Failed to create jobs table: '.$e->getMessage());
        }
    }

    /**
     * Setup the gates.
     */
    private function setupGates(): void
    {
        // Allow only the admin to download and delete backups
        Gate::define('download-backup', function (User $user) {
            return $user->isAdmin();
        });
        Gate::define('delete-backup', function (User $user) {
            return $user->isAdmin();
        });
    }

    /**
     * Register the model event listeners.
     */
    private function registerModelEventListeners(): void
    {
        // Register the event listener
        try {
            // Process playlist on creation
            Playlist::created(fn (Playlist $playlist) => event(new PlaylistCreated($playlist)));
            Playlist::updated(function (Playlist $playlist) {
                // Check if any of the EPG related fields were changed and perform EPG cache busting
                $fields = ['auto_channel_increment', 'channel_start', 'dummy_epg', 'dummy_epg_category', 'dummy_epg_length', 'id_channel_by'];
                if ($playlist->isDirty($fields)) {
                    EpgCacheService::clearPlaylistEpgCacheFile($playlist);
                }
                EpgCacheService::clearIfTvgIdsRenumbered($playlist);

                // Keep auto-generated EPG map names in sync when the playlist is renamed
                if ($playlist->wasChanged('name')) {
                    $previousName = $playlist->getOriginal('name');
                    $playlist->epgMaps()->with('epg:id,name')->lazy()->each(function (EpgMap $map) use ($playlist, $previousName) {
                        $map->setRelation('playlist', $playlist);
                        $map->syncGeneratedName(previousPlaylistName: $previousName);
                    });
                }

                // Fire the updated event
                event(new PlaylistUpdated($playlist));
            });
            Playlist::creating(function (Playlist $playlist) {
                if (! $playlist->user_id) {
                    $playlist->user_id = auth()->id();
                }
                if (! $playlist->sync_interval) {
                    $playlist->sync_interval = '0 0 * * *';
                }
                if (($playlist->xtream_config['url'] ?? false) && Str::endsWith($playlist->xtream_config['url'], '/')) {
                    // Remove trailing slash from Xtream URL
                    $playlist->xtream_config = [
                        ...$playlist->xtream_config,
                        'url' => rtrim($playlist->xtream_config['url'], '/'),
                    ];
                }
                if (! $playlist->uuid) {
                    $playlist->uuid = Str::orderedUuid()->toString();
                }

                return $playlist;
            });
            Playlist::updating(function (Playlist $playlist) {
                if (! $playlist->sync_interval) {
                    $playlist->sync_interval = '0 0 * * *';
                }
                if (($playlist->xtream_config['url'] ?? false) && Str::endsWith($playlist->xtream_config['url'], '/')) {
                    // Remove trailing slash from Xtream URL
                    $playlist->xtream_config = [
                        ...$playlist->xtream_config,
                        'url' => rtrim($playlist->xtream_config['url'], '/'),
                    ];
                }
                if ($playlist->isDirty('short_urls_enabled')) {
                    $playlist->generateShortUrl();
                }
                if ($playlist->isDirty('uuid')) {
                    // If changing the UUID, remove the old short URLs and generate new ones
                    if ($playlist->short_urls_enabled) {
                        $playlist->removeShortUrls();
                        $playlist->generateShortUrl();
                    }
                }

                return $playlist;
            });
            Playlist::deleting(function (Playlist $playlist) {
                Storage::disk('local')->deleteDirectory($playlist->folder_path);
                if ($playlist->uploads && Storage::disk('local')->exists($playlist->uploads)) {
                    Storage::disk('local')->delete($playlist->uploads);
                }

                // Delete DVR recordings through Eloquent (not just the FK cascade) so each
                // recording's deleting hook runs and cleans up its file on the DVR disk —
                // a raw DB cascade would remove the rows but leave the files orphaned.
                $playlist->dvrSetting?->recordings->each->delete();

                // Delete associated viewers (watch progress cascades via FK)
                PlaylistViewer::where('viewerable_type', $playlist->getMorphClass())
                    ->where('viewerable_id', $playlist->id)
                    ->delete();

                // Remove short URLs
                $playlist->removeShortUrls();

                // Delete cached EPG files
                EpgCacheService::clearPlaylistEpgCacheFile($playlist);
                event(new PlaylistDeleted($playlist));

                return $playlist;
            });

            // Process epg on creation
            Epg::created(fn (Epg $epg) => event(new EpgCreated($epg)));
            Epg::updated(function (Epg $epg) {
                // Keep auto-generated EPG map names in sync when the EPG is renamed
                if ($epg->wasChanged('name')) {
                    $previousName = $epg->getOriginal('name');
                    $epg->epgMaps()->with('playlist:id,name')->lazy()->each(function (EpgMap $map) use ($epg, $previousName) {
                        $map->setRelation('epg', $epg);
                        $map->syncGeneratedName(previousEpgName: $previousName);
                    });
                }

                event(new EpgUpdated($epg));
            });
            Epg::creating(function (Epg $epg) {
                if (! $epg->user_id) {
                    $epg->user_id = auth()->id();
                }
                if (! $epg->sync_interval) {
                    $epg->sync_interval = '0 */6 * * *';
                }
                $epg->uuid = Str::orderedUuid()->toString();

                return $epg;
            });
            Epg::updating(function (Epg $epg) {
                if (! $epg->sync_interval) {
                    $epg->sync_interval = '0 */6 * * *';
                }
                // New Schedules Direct credentials lift a recorded permanent login
                // rejection, so the next sync tries them. A different username is a
                // different provider account, so its login cooldown no longer applies.
                if ($epg->isDirty(['sd_username', 'sd_password'])) {
                    $epg->sd_auth_blocked_code = null;
                    $epg->sd_auth_blocked_message = null;
                }
                if ($epg->isDirty('sd_username')) {
                    $epg->sd_login_cooldown_until = null;
                    $epg->sd_cooldown_reason = null;
                    $epg->sd_backoff_attempts = 0;
                }

                return $epg;
            });
            Epg::deleting(function (Epg $epg) {
                Storage::disk('local')->deleteDirectory($epg->folder_path);
                if ($epg->uploads && Storage::disk('local')->exists($epg->uploads)) {
                    Storage::disk('local')->delete($epg->uploads);
                }
                event(new EpgDeleted($epg));

                return $epg;
            });

            // Re-derive an EPG map's auto-generated name when it is re-pointed
            // to a different EPG and/or playlist (e.g. via the resource edit
            // form, which has no name field). Manually renamed maps are left
            // untouched by syncGeneratedName().
            EpgMap::updated(function (EpgMap $map) {
                if (! $map->wasChanged(['epg_id', 'playlist_id'])) {
                    return;
                }

                $previousEpgName = optional(Epg::find($map->getOriginal('epg_id')))->name;
                $previousPlaylistId = $map->getOriginal('playlist_id');
                $previousPlaylistName = $previousPlaylistId
                    ? optional(Playlist::find($previousPlaylistId))->name
                    : null;

                $map->load(['epg:id,name', 'playlist:id,name']);
                $map->syncGeneratedName($previousEpgName, $previousPlaylistName);
            });

            // Merged playlist
            // MergedPlaylist::created(fn(MergedPlaylist $mergedPlaylist) => /* ... */);
            MergedPlaylist::creating(function (MergedPlaylist $mergedPlaylist) {
                if (! $mergedPlaylist->user_id) {
                    $mergedPlaylist->user_id = auth()->id();
                }
                $mergedPlaylist->uuid = Str::orderedUuid()->toString();

                return $mergedPlaylist;
            });
            MergedPlaylist::updating(function (MergedPlaylist $mergedPlaylist) {
                if ($mergedPlaylist->isDirty('short_urls_enabled')) {
                    $mergedPlaylist->generateShortUrl();
                }
                if ($mergedPlaylist->isDirty('uuid')) {
                    // If changing the UUID, remove the old short URLs and generate new ones
                    if ($mergedPlaylist->short_urls_enabled) {
                        $mergedPlaylist->removeShortUrls();
                        $mergedPlaylist->generateShortUrl();
                    }
                }

                return $mergedPlaylist;
            });
            MergedPlaylist::updated(fn (MergedPlaylist $mergedPlaylist) => EpgCacheService::clearIfTvgIdsRenumbered($mergedPlaylist));
            MergedPlaylist::deleting(function (MergedPlaylist $mergedPlaylist) {
                // Remove short URLs
                $mergedPlaylist->removeShortUrls();

                // Delete DVR recordings through Eloquent so each recording's deleting hook
                // runs and cleans up its file on the DVR disk (a raw DB cascade would
                // remove the rows but leave the files orphaned).
                $mergedPlaylist->dvrSetting?->recordings->each->delete();

                // Delete associated viewers (watch progress cascades via FK)
                PlaylistViewer::where('viewerable_type', $mergedPlaylist->getMorphClass())
                    ->where('viewerable_id', $mergedPlaylist->id)
                    ->delete();

                return $mergedPlaylist;
            });

            // Custom playlist
            // CustomPlaylist::created(fn(CustomPlaylist $customPlaylist) => /* ... */);
            CustomPlaylist::creating(function (CustomPlaylist $customPlaylist) {
                if (! $customPlaylist->user_id) {
                    $customPlaylist->user_id = auth()->id();
                }
                $customPlaylist->uuid = Str::orderedUuid()->toString();

                return $customPlaylist;
            });
            CustomPlaylist::updating(function (CustomPlaylist $customPlaylist) {
                if ($customPlaylist->isDirty('short_urls_enabled')) {
                    $customPlaylist->generateShortUrl();
                }
                if ($customPlaylist->isDirty('uuid')) {
                    // If changing the UUID, remove the old short URLs and generate new ones
                    if ($customPlaylist->short_urls_enabled) {
                        $customPlaylist->removeShortUrls();
                        $customPlaylist->generateShortUrl();
                    }

                    // Need to also update any tags with the new type
                    $originalUuid = $customPlaylist->getOriginal('uuid');
                    Tag::query()
                        ->where('type', $originalUuid)
                        ->update(['type' => $customPlaylist->uuid]);
                    Tag::query()
                        ->where('type', $originalUuid.'-category')
                        ->update(['type' => $customPlaylist->uuid.'-category']);
                }

                return $customPlaylist;
            });
            CustomPlaylist::updated(fn (CustomPlaylist $customPlaylist) => EpgCacheService::clearIfTvgIdsRenumbered($customPlaylist));
            CustomPlaylist::deleting(function (CustomPlaylist $customPlaylist) {
                // Remove short URLs
                $customPlaylist->removeShortUrls();

                // Delete DVR recordings through Eloquent so each recording's deleting hook
                // runs and cleans up its file on the DVR disk (a raw DB cascade would
                // remove the rows but leave the files orphaned).
                $customPlaylist->dvrSetting?->recordings->each->delete();

                // Cleanup tags
                Tag::query()
                    ->where('type', $customPlaylist->uuid)
                    ->orWhere('type', $customPlaylist->uuid.'-category')
                    ->delete();

                // Delete associated viewers (watch progress cascades via FK)
                PlaylistViewer::where('viewerable_type', $customPlaylist->getMorphClass())
                    ->where('viewerable_id', $customPlaylist->id)
                    ->delete();

                return $customPlaylist;
            });

            // Groups
            Group::updated(function (Group $group) {
                $changes = $group->getChanges();
                if (isset($changes['name'])) {
                    // Update the name of the group in the channels
                    $group->channels()
                        ->update(['group' => $group->name]);
                }

                // Channels without their own AED profile inherit the group's, and AED
                // programmes are built into the cached EPG output files.
                if (array_key_exists('aed_profile_id', $changes) && $group->playlist_id) {
                    EpgCacheService::clearForGroup($group->id, (int) $group->playlist_id);
                }
            });

            // Custom playlist group/category tags: propagate renames into bouquets
            // and alias group filters (issue #1391). See TagRenamePropagationService.
            Tag::updated(fn (Tag $tag) => TagRenamePropagationService::handle($tag));

            // Auto-generate UUID for channels
            Channel::creating(function (Channel $channel) {
                if (empty($channel->uuid)) {
                    $channel->uuid = Str::orderedUuid()->toString();
                }
            });

            // A changed EPG mapping or AED profile is saved immediately, but the generated
            // XMLTV/gzip output files are served from an output cache that is otherwise only
            // invalidated by the sync/mapping job chains. Without this, a manual EPG
            // reassignment or AED profile change through the Channel edit form or the EPG
            // viewer leaves stale output files with the old programmes until that cache's
            // own TTL expires.
            Channel::updated(function (Channel $channel) {
                if (! $channel->wasChanged(['epg_channel_id', 'aed_profile_id'])) {
                    return;
                }

                EpgCacheService::clearForChannelIds([$channel->id]);
            });

            // Failover channels
            ChannelFailover::creating(function (ChannelFailover $channelFailover) {
                if (! $channelFailover->user_id) {
                    $channelFailover->user_id = auth()->id();
                }

                return $channelFailover;
            });

            // PlayslistAlias
            PlaylistAlias::creating(function (PlaylistAlias $playlistAlias) {
                if (! $playlistAlias->user_id) {
                    $playlistAlias->user_id = auth()->id();
                }
                if (($playlistAlias->xtream_config['url'] ?? false) && Str::endsWith($playlistAlias->xtream_config['url'], '/')) {
                    // Remove trailing slash from Xtream URL
                    $playlistAlias->xtream_config = [
                        ...$playlistAlias->xtream_config,
                        'url' => rtrim($playlistAlias->xtream_config['url'], '/'),
                    ];
                }
                $playlistAlias->uuid = Str::orderedUuid()->toString();

                return $playlistAlias;
            });
            PlaylistAlias::updating(function (PlaylistAlias $playlistAlias) {
                if (($playlistAlias->xtream_config['url'] ?? false) && Str::endsWith($playlistAlias->xtream_config['url'], '/')) {
                    // Remove trailing slash from Xtream URL
                    $playlistAlias->xtream_config = [
                        ...$playlistAlias->xtream_config,
                        'url' => rtrim($playlistAlias->xtream_config['url'], '/'),
                    ];
                }
                if ($playlistAlias->isDirty('short_urls_enabled')) {
                    $playlistAlias->generateShortUrl();
                }
                if ($playlistAlias->isDirty('uuid')) {
                    // If changing the UUID, remove the old short URLs and generate new ones
                    if ($playlistAlias->short_urls_enabled) {
                        $playlistAlias->removeShortUrls();
                        $playlistAlias->generateShortUrl();
                    }
                }
                if ($playlistAlias->isDirty(['playlist_id', 'custom_playlist_id', 'merged_playlist_id'])) {
                    // The alias now points at a different playlist/custom playlist, so its
                    // cached EPG XML (generated against the previous target) is stale.
                    EpgCacheService::clearPlaylistEpgCacheFile($playlistAlias);

                    // Bouquets only apply to aliases of their own playlist (see the
                    // BouquetPlaylistAlias attach guard), so the previous target's
                    // bouquets would otherwise keep filtering the new one.
                    $staleBouquetIds = $playlistAlias->bouquets()->get()
                        ->reject(fn (Bouquet $bouquet): bool => $bouquet->appliesTo($playlistAlias))
                        ->modelKeys();
                    if ($staleBouquetIds !== []) {
                        $playlistAlias->bouquets()->detach($staleBouquetIds);
                    }
                }

                return $playlistAlias;
            });
            PlaylistAlias::deleting(function (PlaylistAlias $playlistAlias) {
                // Remove short URLs
                $playlistAlias->removeShortUrls();

                // Delete associated viewers (watch progress cascades via FK)
                PlaylistViewer::where('viewerable_type', $playlistAlias->getMorphClass())
                    ->where('viewerable_id', $playlistAlias->id)
                    ->delete();

                return $playlistAlias;
            });

            // Bouquets (issue #1391)
            //
            // Everything hangs off `saving`, which fires before `creating` on a new
            // model: the owner has to be assigned before the ownership check below
            // runs, so a bouquet created without an explicit user_id (relying on the
            // auth()->id() fallback) still passes it.
            Bouquet::saving(function (Bouquet $bouquet) {
                if (! $bouquet->user_id) {
                    $bouquet->user_id = auth()->id();
                }

                $hasPlaylist = $bouquet->playlist_id !== null;
                $hasCustom = $bouquet->custom_playlist_id !== null;
                $hasMerged = $bouquet->merged_playlist_id !== null;
                if (count(array_filter([$hasPlaylist, $hasCustom, $hasMerged])) !== 1) {
                    throw new InvalidArgumentException('A bouquet must target exactly one of playlist_id, custom_playlist_id or merged_playlist_id.');
                }
                if ($hasCustom) {
                    // Auto-include is a provider-sync concept; custom playlists never sync.
                    $bouquet->auto_include_new_live = false;
                    $bouquet->auto_include_new_vod = false;
                    $bouquet->auto_include_live_patterns = null;
                    $bouquet->auto_include_vod_patterns = null;
                }

                // The hidden target FK is otherwise a name-existence oracle for other
                // users' playlists (the staleness callout would reveal group/tag names
                // on a playlist the requester doesn't own) - confirm the target actually
                // belongs to this bouquet's user. No auth() dependency: this must also
                // hold during queue-context saves (e.g. applyProviderRenames()).
                $target = match (true) {
                    $hasPlaylist => Playlist::find($bouquet->playlist_id),
                    $hasCustom => CustomPlaylist::find($bouquet->custom_playlist_id),
                    default => MergedPlaylist::find($bouquet->merged_playlist_id),
                };
                if (! $target || $target->user_id !== $bouquet->user_id) {
                    throw new InvalidArgumentException('A bouquet must target a playlist owned by its user.');
                }

                return $bouquet;
            });
            Bouquet::updated(function (Bouquet $bouquet) {
                if ($bouquet->wasChanged('group_selections')) {
                    // Selections feed attached aliases' effective filters - their cached
                    // EPG XML was generated against the old selection.
                    $bouquet->playlistAliases->each(
                        fn (PlaylistAlias $alias) => EpgCacheService::clearPlaylistEpgCacheFile($alias)
                    );
                }
            });
            Bouquet::deleting(function (Bouquet $bouquet) {
                // Pivot rows cascade at the DB level (no pivot events fire there), so
                // clear the attached aliases' caches while they are still attached.
                $bouquet->playlistAliases->each(
                    fn (PlaylistAlias $alias) => EpgCacheService::clearPlaylistEpgCacheFile($alias)
                );

                return $bouquet;
            });

            // StreamProfile
            StreamProfile::creating(function (StreamProfile $streamProfile) {
                if (! $streamProfile->user_id) {
                    $streamProfile->user_id = auth()->id();
                }

                return $streamProfile;
            });

            // MediaServerIntegration
            MediaServerIntegration::created(function (MediaServerIntegration $integration) {
                // Dispatch initial sync job
                dispatch(new SyncMediaServer($integration->id));

                return $integration;
            });
            MediaServerIntegration::deleting(function (MediaServerIntegration $integration) {
                // Remove any associated Playlists
                $integration->playlist()->delete();

                return $integration;
            });

            // Network
            Network::creating(function (Network $network) {
                if (empty($network->uuid)) {
                    $network->uuid = Str::uuid()->toString();
                }

                if (! in_array($network->schedule_type, ['sequential', 'shuffle', 'manual'], true)) {
                    Log::warning('Network created with invalid schedule_type, defaulting to sequential', [
                        'schedule_type' => $network->schedule_type,
                    ]);

                    $network->schedule_type = 'sequential';
                }
            });
            Network::updating(function (Network $network) {
                if ($network->isDirty('schedule_type') && ! in_array($network->schedule_type, ['sequential', 'shuffle', 'manual'], true)) {
                    Log::warning('Network updated with invalid schedule_type, defaulting to sequential', [
                        'schedule_type' => $network->schedule_type,
                    ]);

                    $network->schedule_type = 'sequential';
                }
            });
            // Keep the network's channel projection current (issue #1303).
            Network::created(fn (Network $network) => app(NetworkChannelSyncService::class)->syncNetwork($network));
            Network::updated(function (Network $network) {
                // Broadcast state saves don't touch any projected attribute, so
                // they skip this entirely.
                if ($network->wasChanged(NetworkChannelSyncService::PROJECTED_ATTRIBUTES)) {
                    app(NetworkChannelSyncService::class)->syncNetwork($network);
                }
            });
            Network::deleting(function (Network $network) {
                // Ensure any running broadcast is stopped and HLS files are removed
                try {
                    app(NetworkBroadcastService::class)->stop($network);
                } catch (Throwable $e) {
                    Log::warning('Failed to stop network broadcast during deletion', [
                        'network_id' => $network->id,
                        'error' => $e->getMessage(),
                    ]);
                }

                app(NetworkChannelSyncService::class)->removeNetwork($network);
            });

            // ChannelScrubber
            ChannelScrubber::creating(function (ChannelScrubber $scrubber) {
                if (! $scrubber->user_id) {
                    $scrubber->user_id = auth()->id();
                }
                $scrubber->uuid = Str::orderedUuid()->toString();

                return $scrubber;
            });
            ChannelScrubber::created(function (ChannelScrubber $scrubber) {
                $scrubber->update(['status' => Status::Processing, 'progress' => 0]);
                dispatch(new ProcessChannelScrubber($scrubber->id));
            });

            // StreamFileSetting
            StreamFileSetting::creating(function (StreamFileSetting $setting) {
                if (! $setting->user_id) {
                    $setting->user_id = auth()->id();
                }

                return $setting;
            });

            // Auto-create Admin PlaylistViewer on new playlist/alias creation
            $autoCreateAdminViewer = function ($record) {
                $adminUser = User::where('is_admin', true)->first();
                if (! $adminUser) {
                    return;
                }
                PlaylistViewer::create([
                    'ulid' => (string) Str::ulid(),
                    'name' => $adminUser->name,
                    'is_admin' => true,
                    'viewerable_type' => $record->getMorphClass(),
                    'viewerable_id' => $record->id,
                ]);
            };

            Playlist::created($autoCreateAdminViewer);
            CustomPlaylist::created($autoCreateAdminViewer);
            MergedPlaylist::created($autoCreateAdminViewer);
            PlaylistAlias::created($autoCreateAdminViewer);

            // ...

        } catch (Throwable $e) {
            // Log the error
            report($e);
        }
    }

    /**
     * Register the Filament hooks.
     */
    private function registerFilamentHooks(): void
    {
        // Add footer view
        FilamentView::registerRenderHook(
            PanelsRenderHook::FOOTER,
            fn () => view('footer')
        );

        // Privacy mode: blur URLs and credentials marked with .privacy-sensitive
        FilamentView::registerRenderHook(
            PanelsRenderHook::HEAD_END,
            function (): string {
                try {
                    return app(GeneralSettings::class)->privacy_mode
                        ? view('components.privacy-mode-styles')->render()
                        : '';
                } catch (Throwable $e) {
                    return '';
                }
            }
        );
    }

    /**
     * Setup the API.
     */
    private function setupApi(): void
    {
        // Add log viewer auth
        $userPreferences = app(GeneralSettings::class);
        try {
            $showApiDocs = $userPreferences->show_api_docs;
        } catch (Exception $e) {
            $showApiDocs = false;
        }

        // Allow access to api docs
        Gate::define('viewApiDocs', function (User $user) use ($showApiDocs) {
            return $showApiDocs && $user->isAdmin();
        });

        // Configure the API
        Scramble::configure()
            ->routes(function (Route $route) {
                return ! Str::startsWith($route->uri, 'playlist/v/') && Str::startsWith($route->uri, [
                    'playlist/',
                    'custom-playlist/',
                    'epg/',
                    'user/',
                    'channel/',
                    'recordings',
                    'series-rules',
                    'proxy/',
                    'group/',
                    'player_api.php',
                ]);
            })
            ->withDocumentTransformers(function (OpenApi $openApi) {
                $openApi->secure(
                    SecurityScheme::http('bearer')
                );

                if (blank(config('scramble.info.version'))) {
                    $openApi->info->setVersion((string) config('dev.version'));
                }
            })
            ->withDocumentTransformers(DocumentXtreamApiResponses::class)
            ->withDocumentTransformers(PruneUnreferencedSchemas::class)
            ->withOperationTransformers(DocumentDvrAuthenticationErrors::class)
            ->withOperationTransformers(MergeSameStatusResponses::class);
    }

    /**
     * Inject the Copilot API key stored in GeneralSettings into the Laravel AI
     * provider config so it takes effect at request time without requiring an
     * env var to be set. This runs after settings are available and before any
     * AI requests are made.
     */
    private function applyCopilotApiKeyFromSettings(): void
    {
        try {
            $settings = app(GeneralSettings::class);

            if (! empty($settings->copilot_api_key) && ! empty($settings->copilot_provider)) {
                config(["ai.providers.{$settings->copilot_provider}.key" => $settings->copilot_api_key]);
            }

            if (! empty($settings->copilot_url) && CopilotProvider::supportsCustomUrl($settings->copilot_provider)) {
                config(["ai.providers.{$settings->copilot_provider}.url" => CopilotProvider::normalizeUrl($settings->copilot_provider, $settings->copilot_url)]);
            }

            // The Copilot stream request carries its conversation ID, which doubles as
            // a stable per-conversation session ID for providers that require one.
            $conversationId = request()->input('conversation_id');
            $headers = CopilotProvider::requestHeaders(
                $settings->copilot_provider,
                is_string($conversationId) ? $conversationId : null,
            );

            if ($headers !== []) {
                config(["ai.providers.{$settings->copilot_provider}.headers" => $headers]);
            }
        } catch (Throwable) {
            // Settings may not be available during fresh installs / migrations
        }
    }

    /**
     * Apply the user-defined application timezone from settings when the
     * TZ environment variable is not explicitly set.
     *
     * When TZ is defined in the environment it always takes priority (matching
     * standard Laravel / PHP behaviour). Otherwise, the value stored in
     * GeneralSettings::app_timezone is applied so that all PHP date/Carbon
     * calls use the correct timezone throughout the application.
     */
    private function applyTimezoneFromSettings(): void
    {
        // TZ environment variable always takes priority
        $envTimezone = config('dev.timezone');
        if (! empty($envTimezone)) {
            $this->setApplicationTimezone($envTimezone);

            return;
        }

        try {
            $settings = app(GeneralSettings::class);
            $timezone = $settings->app_timezone;

            if (! empty($timezone) && in_array($timezone, \DateTimeZone::listIdentifiers(), true)) {
                $this->setApplicationTimezone($timezone);
            }
        } catch (Throwable) {
            // Settings may not be available during fresh installs / migrations
        }
    }

    /**
     * Apply a timezone consistently across the application and database.
     */
    private function setApplicationTimezone(string $timezone): void
    {
        config(['app.timezone' => $timezone]);
        date_default_timezone_set($timezone);

        // Sync the database session timezone so that timestamps stored via
        // PostgreSQL's timestamptz columns use the correct offset.
        $connection = config('database.default');
        if (config("database.connections.{$connection}.driver") === 'pgsql') {
            config(["database.connections.{$connection}.timezone" => $timezone]);
        }
    }

    /**
     * Setup the services.
     */
    public function setupServices(): void
    {
        // Register the date format service
        $this->app->singleton(DateFormatService::class);

        // Register the proxy service
        $this->app->singleton('proxy', function () {
            return new ProxyService;
        });

        // Register the playlist url service
        $this->app->singleton('playlist', function () {
            return new PlaylistService;
        });

        // Register the sort service
        $this->app->singleton('sort', function () {
            return new SortService;
        });
    }

    /**
     * Register Livewire components.
     */
    private function registerLivewireComponents(): void
    {
        // Register the backup destination list records component
        Livewire::component('backup-destination-list-records', BackupDestinationListRecords::class);

        // Register the TMDB search component
        Livewire::component('tmdb-search', TmdbSearch::class);
        // Replaces the package's registration; package providers boot before this one.
        Livewire::component('filament-copilot-chat', CopilotChat::class);
    }

    /**
     * Register the OIDC Socialite driver when OIDC authentication is enabled.
     */
    private function registerOidcProvider(): void
    {
        if (! config('services.oidc.enabled')) {
            return;
        }

        Event::listen(
            SocialiteWasCalled::class,
            [OIDCExtendSocialite::class, 'handle'],
        );
    }

    /**
     * Configure Filament v4 to preserve v3 behavior.
     */
    private function configureFilamentV3Compatibility(): void
    {
        // Preserve v3 file upload behavior (public visibility)
        FileUpload::configureUsing(fn (FileUpload $fileUpload) => $fileUpload
            ->visibility('public'));

        ImageColumn::configureUsing(fn (ImageColumn $imageColumn) => $imageColumn
            ->visibility('public'));

        ImageEntry::configureUsing(fn (ImageEntry $imageEntry) => $imageEntry
            ->visibility('public'));

        // // Preserve v3 table filter behavior (not deferred)
        // \Filament\Tables\Table::configureUsing(fn(\Filament\Tables\Table $table) => $table
        //     ->deferFilters(false)
        //     ->paginationPageOptions([5, 10, 25, 50, 'all']));

        // Preserve v3 layout component behavior (column span full)
        Fieldset::configureUsing(fn (Fieldset $fieldset) => $fieldset
            ->columnSpanFull());

        Grid::configureUsing(fn (Grid $grid) => $grid
            ->columnSpanFull());

        Section::configureUsing(fn (Section $section) => $section
            ->columnSpanFull());

        // Preserve v3 unique validation behavior (not ignoring record by default)
        Field::configureUsing(fn (Field $field) => $field
            ->uniqueValidationIgnoresRecordByDefault(false));
    }

    /**
     * Configure global Filament resource defaults.
     */
    private function configureFilamentGlobalDefaults(): void
    {
        // Enable reorderable columns on all tables by default
        Table::configureUsing(fn (Table $table) => $table
            ->reorderableColumns()
            ->deferColumnManager(false)
        );
    }
}
