<?php

namespace App\Services;

use App\Enums\DefaultAuthMode;
use App\Jobs\AddGroupsToCustomPlaylist;
use App\Jobs\AddItemsToCustomPlaylist;
use App\Jobs\AddItemsToCustomPlaylistChunk;
use App\Jobs\DetachItemsFromCustomPlaylistChunk;
use App\Jobs\MergeChannels;
use App\Jobs\MergeEpisodes;
use App\Jobs\UnmergeChannels;
use App\Jobs\UnmergeEpisodes;
use App\Models\Bouquet;
use App\Models\Category;
use App\Models\Channel;
use App\Models\CustomPlaylist;
use App\Models\Group;
use App\Models\MergedPlaylist;
use App\Models\Playlist;
use App\Models\PlaylistAlias;
use App\Models\PlaylistAuth;
use App\Models\Series;
use App\Models\User;
use App\Settings\GeneralSettings;
use Carbon\Carbon;
use Closure;
use Exception;
use Filament\Actions\Action;
use Filament\Actions\BulkAction;
use Filament\Forms\Components\Field;
use Filament\Forms\Components\Radio;
use Filament\Forms\Components\Repeater;
use Filament\Forms\Components\Select;
use Filament\Forms\Components\TagsInput;
use Filament\Forms\Components\TextInput;
use Filament\Forms\Components\Toggle;
use Filament\Notifications\Notification;
use Filament\Schemas\Components\Fieldset;
use Filament\Schemas\Components\Utilities\Get;
use Filament\Schemas\Components\Utilities\Set;
use Filament\Support\Enums\Width;
use Illuminate\Bus\Batch;
use Illuminate\Contracts\Bus\Dispatcher;
use Illuminate\Database\Eloquent\Builder;
use Illuminate\Database\Eloquent\Collection;
use Illuminate\Database\Eloquent\Model;
use Illuminate\Http\Request;
use Illuminate\Support\Collection as SupportCollection;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\Cache;
use Illuminate\Support\Facades\DB;
use Illuminate\Support\Facades\Log;
use Illuminate\Support\LazyCollection;
use Illuminate\Support\Str;
use Spatie\Tags\Tag;
use Throwable;

/**
 * Service to handle playlist-related operations.
 */
class PlaylistService
{
    /**
     * Number of items processed per chunk job when bulk-updating custom playlist
     * membership and tags.
     */
    public const CUSTOM_PLAYLIST_CHUNK_SIZE = 1000;

    /**
     * Kodi IPTV Simple catchup date specifiers mapped to PHP date() characters.
     *
     * @var array<string, string>
     */
    private const CATCHUP_DATE_SPECIFIERS = [
        'Y' => 'Y',
        'm' => 'm',
        'd' => 'd',
        'H' => 'H',
        'M' => 'i',
        'S' => 's',
    ];

    /**
     * Get the base URL of the application, including port if set
     *
     * @return string
     */
    public static function getBaseUrl($path = '')
    {
        // Normalize path
        if (empty($path)) {
            $path = null;
        }

        // Check if override URL is set in config
        $proxyUrlOverride = config('proxy.url_override');

        // See if override settings apply
        if (! $proxyUrlOverride || empty($proxyUrlOverride)) {
            try {
                $settings = app(GeneralSettings::class);
                $proxyUrlOverride = $settings->url_override ?? null;
            } catch (Exception $e) {
            }
        }
        if ($proxyUrlOverride) {
            return rtrim($proxyUrlOverride, '/').($path ? '/'.ltrim($path, '/') : '');
        }

        // Manually construct base URL to ensure port is included (if not using HTTPS)
        $url = rtrim(config('app.url'), '/');
        $port = config('app.port');
        if (! Str::contains($url, 'https') && $port && ! Str::contains($url, ':'.$port)) {
            $url .= ':'.$port;
        }

        return $url.($path ? '/'.ltrim($path, '/') : '');
    }

    /**
     * Get URLs for the given playlist
     *
     * @param  Playlist|MergedPlaylist|CustomPlaylist|PlaylistAlias  $playlist
     * @return array
     */
    public static function getUrls($playlist)
    {
        // URLs can only contain one set of credentials
        $playlistAuth = self::getOutputCredentials($playlist);
        $auth = null;
        if ($playlistAuth) {
            $auth = '?username='.urlencode($playlistAuth->username).'&password='.urlencode($playlistAuth->password);
        }

        // Get the base URLs
        // Build a path-based auth suffix for HDHR when auth is present. We keep query auth for
        // other endpoints (M3U/EPG) to retain backwards compatibility.
        $hdhrAuthPath = '';
        if ($playlistAuth) {
            $hdhrAuthPath = '/'.rawurlencode($playlistAuth->username).'/'.rawurlencode($playlistAuth->password);
        }

        if ($playlist->short_urls_enabled) {
            $shortUrls = collect($playlist->short_urls)->keyBy('type');

            $m3uData = $shortUrls->get('m3u');
            $hdhrData = $shortUrls->get('hdhr');
            $epgData = $shortUrls->get('epg');
            $epgZipData = $shortUrls->get('epg_zip');

            $m3uUrl = $m3uData ? url('/s/'.$m3uData['key']) : null;
            // For HDHR short URLs we append the auth path (if present). The short URL forwarding
            // will preserve the extra path so the final redirect becomes /{uuid}/hdhr/{user}/{pass}
            $hdhrUrl = $hdhrData ? url('/s/'.$hdhrData['key'].$hdhrAuthPath) : null;
            $epgUrl = $epgData ? url('/s/'.$epgData['key']) : null;

            // Since zipped url was added later, it might not be present in the short urls
            // Default to the route if not found
            $epgZipUrl = $epgZipData
                ? url('/s/'.$epgZipData['key'])
                : route('epg.generate.compressed', ['uuid' => $playlist->uuid]);
        } else {
            $m3uUrl = route('playlist.generate', ['uuid' => $playlist->uuid]);
            $epgUrl = route('epg.generate', ['uuid' => $playlist->uuid]);
            $epgZipUrl = route('epg.generate.compressed', ['uuid' => $playlist->uuid]);
            if ($hdhrAuthPath) {
                $hdhrUrl = PlaylistUrlService::credentialRoute('playlist.hdhr.overview.auth', [
                    'uuid' => $playlist->uuid,
                    'username' => $playlistAuth->username,
                    'password' => $playlistAuth->password,
                ]);
            } else {
                $hdhrUrl = route('playlist.hdhr.overview', ['uuid' => $playlist->uuid]);
            }
        }

        // If auth set, append auth query parameters to URLs that expect query auth (M3U, EPG)
        if ($auth) {
            if ($m3uUrl) {
                $m3uUrl .= $auth;
            }
            // Do NOT append query auth to HDHR because many HDHR clients ignore query strings.
        }

        // Return the results
        return [
            'm3u' => $m3uUrl,
            'hdhr' => $hdhrUrl,
            'epg' => $epgUrl,
            'epg_zip' => $epgZipUrl,
            'authEnabled' => $playlistAuth ? true : false,
        ];
    }

    /**
     * The credentials to embed in a playlist's M3U/HDHR URLs: the first enabled
     * unexpired Playlist Auth, then an alias' own credentials, then the owner's Custom
     * Password login. UUID login leaves the URLs credential-free (the UUID in the
     * path already grants access), and a disabled default login has none to give.
     *
     * @param  Playlist|MergedPlaylist|CustomPlaylist|PlaylistAlias  $playlist
     * @return object{username: string, password: string}|null
     */
    public static function getOutputCredentials($playlist): ?object
    {
        if (method_exists($playlist, 'playlistAuths')) {
            $playlistAuth = $playlist->playlistAuths()->where('enabled', true)->notExpired()->first();
            if ($playlistAuth) {
                return $playlistAuth;
            }
        }

        if ($playlist instanceof PlaylistAlias && $playlist->authObject && ! $playlist->isExpired()) {
            return $playlist->authObject;
        }

        return $playlist->getDefaultAuthMode() === DefaultAuthMode::Custom
            ? $playlist->getDefaultAuthCredentials()
            : null;
    }

    /**
     * Get Xtream API info for the given playlist: the owner's default login
     * (password = UUID or custom password, null when disabled), or an alias'
     * own credentials when set (mode is then null).
     *
     * @param  Playlist|MergedPlaylist|CustomPlaylist|PlaylistAlias  $playlist
     * @return array{url: string, username: string, password: ?string, mode: ?DefaultAuthMode}
     */
    public static function getXtreamInfo($playlist)
    {
        $auth = [
            'username' => $playlist->user->name,
            'password' => $playlist->getDefaultAuthPassword(),
            'mode' => $playlist->getDefaultAuthMode(),
        ];
        // For PlaylistAlias, override default auth if set
        if ($playlist instanceof PlaylistAlias && $playlist->authObject) {
            $auth = [
                'username' => $playlist->authObject->username,
                'password' => $playlist->authObject->password,
                'mode' => null,
            ];
        }

        // Return the results
        return [
            'url' => url(''), // Base URL of the application
            ...$auth,
        ];
    }

    /**
     * Get the media flow proxy server URL
     *
     * @return string
     */
    public function getMediaFlowProxyServerUrl()
    {
        $settings = $this->getMediaFlowSettings();
        $proxyUrl = rtrim($settings['mediaflow_proxy_url'], '/');
        if ($settings['mediaflow_proxy_port']) {
            $proxyUrl .= ':'.$settings['mediaflow_proxy_port'];
        }

        return $proxyUrl;
    }

    /**
     * Build a MediaFlow Proxy URL for an arbitrary stream URL.
     * Uses /proxy/hls/manifest.m3u8 for HLS (.m3u8) streams and /proxy/stream for everything else.
     */
    public function buildMediaFlowStreamUrl(string $streamUrl): string
    {
        $settings = $this->getMediaFlowSettings();
        $proxyUrl = $this->getMediaFlowProxyServerUrl();
        $filename = parse_url($streamUrl, PHP_URL_PATH) ?? '';
        $endpoint = str_ends_with($filename, '.m3u8') ? '/proxy/hls/manifest.m3u8' : '/proxy/stream';

        return $proxyUrl.$endpoint.'?d='.urlencode($streamUrl).'&api_password='.$settings['mediaflow_proxy_password'];
    }

    /**
     * Get the media flow proxy URLs for the given playlist
     *
     * @param  Playlist|MergedPlaylist|CustomPlaylist|PlaylistAlias  $playlist
     * @return array{m3u: string, epg: string, xtream: array{server: string, default: array{username: string, password: string}|null, default_mode: ?DefaultAuthMode, auths: list<array{name: string, username: string, password: string}>}, authEnabled: bool}
     */
    public function getMediaFlowProxyUrls($playlist)
    {
        // URLs can only contain one set of credentials
        $playlistAuth = self::getOutputCredentials($playlist);
        $auth = '';
        if ($playlistAuth) {
            $auth = '?username='.urlencode($playlistAuth->username).'&password='.urlencode($playlistAuth->password);
        }

        $settings = $this->getMediaFlowSettings();
        $proxyUrl = rtrim($settings['mediaflow_proxy_url'], '/');
        if ($settings['mediaflow_proxy_port']) {
            $proxyUrl .= ':'.$settings['mediaflow_proxy_port'];
        }

        // M3U URL: /proxy/hls/manifest.m3u8?d={playlistUrl}&api_password={password}
        // The inner playlist URL is urlencode()'d so its own query params don't pollute the outer query string.
        $playlistRoute = route('playlist.generate', ['uuid' => $playlist->uuid]).$auth;
        $m3uUrl = $proxyUrl.'/proxy/hls/manifest.m3u8?d='.urlencode($playlistRoute);

        // Check if we're adding user-agent headers
        if ($settings['mediaflow_proxy_playlist_user_agent']) {
            $m3uUrl .= '&h_user-agent='.urlencode($playlist->user_agent);
        } elseif ($settings['mediaflow_proxy_user_agent']) {
            $m3uUrl .= '&h_user-agent='.urlencode($settings['mediaflow_proxy_user_agent']);
        }
        $m3uUrl .= '&api_password='.$settings['mediaflow_proxy_password'];

        // EPG URL: /proxy/epg?d={epgUrl}&api_password={password}
        // EPG is resolved by UUID only; no auth query params needed.
        $epgRoute = route('epg.generate', ['uuid' => $playlist->uuid]);
        $epgUrl = $proxyUrl.'/proxy/epg?d='.urlencode($epgRoute).'&api_password='.$settings['mediaflow_proxy_password'];

        // Xtream Codes proxy credentials — mirrors getXtreamInfo() structure.
        // Format: username = base64("{app_url}:{xtream_username}:{mediaflow_api_password}"), password = xtream_password
        $appUrl = rtrim(url('/'), '/');
        $mfApiPassword = $settings['mediaflow_proxy_password'];

        // Default credentials match getXtreamInfo(): the owner's default login, or alias overrides if set.
        // Null when the default login is disabled.
        $defaultXtream = self::getXtreamInfo($playlist);

        $xtream = [
            'server' => $proxyUrl,
            'default' => $defaultXtream['password'] === null ? null : [
                'username' => base64_encode("{$appUrl}:{$defaultXtream['username']}:{$mfApiPassword}"),
                'password' => $defaultXtream['password'],
            ],
            'default_mode' => $defaultXtream['mode'],
            'auths' => [],
        ];

        if (method_exists($playlist, 'playlistAuths')) {
            foreach ($playlist->playlistAuths as $auth) {
                $xtream['auths'][] = [
                    'name' => $auth->name,
                    'username' => base64_encode("{$appUrl}:{$auth->username}:{$mfApiPassword}"),
                    'password' => $auth->password,
                ];
            }
        }

        return [
            'm3u' => $m3uUrl,
            'epg' => $epgUrl,
            'xtream' => $xtream,
            'authEnabled' => (bool) $playlistAuth,
        ];
    }

    /**
     * Resolve a playlist by its UUID
     *
     * @param  string  $uuid
     * @return Playlist|MergedPlaylist|CustomPlaylist|PlaylistAlias|null
     */
    public function resolvePlaylistByUuid($uuid)
    {
        // First try to find primary playlist
        $playlist = Playlist::where('uuid', $uuid)->first();
        if ($playlist) {
            return $playlist;
        }

        // Then try merged playlist
        $playlist = MergedPlaylist::where('uuid', $uuid)->first();
        if ($playlist) {
            return $playlist;
        }

        // Then try custom playlist
        $playlist = CustomPlaylist::where('uuid', $uuid)->first();
        if ($playlist) {
            return $playlist;
        }

        // Finally try playlist alias
        $alias = PlaylistAlias::where('uuid', $uuid)->first();
        if ($alias) {
            return $alias; // Return the alias itself, not the underlying playlist
        }

        return null;
    }

    public static function getChannelBaseUrl(Playlist|PlaylistAlias $source, $channelId): string
    {
        $config = $source instanceof PlaylistAlias
            ? $source->getPrimaryCredentialConfig()
            : $source->xtream_config;

        if (! $config) {
            return '';
        }

        $baseUrl = rtrim($config['url'], '/');
        $username = $config['username'];
        $password = $config['password'];

        return "{$baseUrl}/live/{$username}/{$password}/{$channelId}";
    }

    public static function getSeriesBaseUrl(Playlist|PlaylistAlias $source, $seriesId): string
    {
        $config = $source instanceof PlaylistAlias
            ? $source->getPrimaryCredentialConfig()
            : $source->xtream_config;

        if (! $config) {
            return '';
        }

        $baseUrl = rtrim($config['url'], '/');
        $username = $config['username'];
        $password = $config['password'];

        return "{$baseUrl}/series/{$username}/{$password}/{$seriesId}";
    }

    /**
     * Truncate a filename (without extension) to fit within the filesystem's
     * 255-byte per-component limit. Uses mb_strcut() so multibyte UTF-8
     * characters (e.g. accented French letters) are never split mid-sequence.
     *
     * @param  string  $name  The filename without extension.
     * @param  string  $ext  The extension including its leading dot (e.g. '.strm').
     * @param  int  $maxBytes  Maximum bytes for the full component (default 255).
     */
    public static function truncateFilename(string $name, string $ext = '', int $maxBytes = 255): string
    {
        $allowedBytes = $maxBytes - strlen($ext);

        if (strlen($name) <= $allowedBytes) {
            return $name;
        }

        // mb_strcut trims at a byte boundary that does not split a multibyte char.
        return rtrim(mb_strcut($name, 0, $allowedBytes, 'UTF-8'));
    }

    public static function makeFilesystemSafe(string $name, $replaceWith = ' '): string
    {
        switch ($replaceWith) {
            case 'space':
                $replaceWith = ' ';
                break;
            case 'underscore':
                $replaceWith = '_';
                break;
            case 'dash':
                $replaceWith = '-';
                break;
            case 'remove':
                $replaceWith = '';
                break;
            case 'period':
                $replaceWith = '.';
                break;
            default:
                $replaceWith = ' ';
                break;
        }

        // Replace filesystem-unsafe characters but preserve Unicode characters
        $unsafe = ['/', '\\', ':', '*', '?', '"', '<', '>', '|', "\0"];
        $safe = str_replace($unsafe, $replaceWith, $name);

        // Remove multiple spaces and trim
        $safe = preg_replace('/\s+/', ' ', trim($safe));

        // Remove leading/trailing dots (Windows limitation)
        $safe = trim($safe, '. ');

        return $safe ?: 'Unnamed';
    }

    public static function getEpisodeExample(): object
    {
        // Minimal example data for an episode to use for the path preview
        return (object) [
            'episode_num' => 1,
            'title' => 'Izuku Midoriya: Origin',
            'container_extension' => 'mkv',
            'info' => (object) [
                'season' => 1,
                'tmdb_id' => 1176693,
                'movie_image' => 'http://m3ueditor.test/logo-proxy/aHR0cDovLzIzLjIyNy4xNDcuMTcyOjgwL2ltYWdlcy9mODQyYjlkYTA5YWFjODFlYWRlYzU0YzY0NWU1ZDE3OS5qcGc=',
            ],
            'category' => 'Anime',
            'series' => (object) [
                'name' => 'My Hero Academia (2016)',
                'release_date' => '2016-04-03',
                'tmdb_id' => 65930,
                'metadata' => [
                    'name' => 'My Hero Academia (2016)',
                    'tmdb_id' => 65930,
                ],
            ],
        ];
    }

    public static function getVodExample(): object
    {
        // Minimal example data for VOD to use for the path preview
        return (object) [
            'title' => 'John Wick Chapter 4',
            'year' => '2023',
            'group' => '4K',
            'info' => [
                'name' => 'John Wick: Chapter 4',
                'tmdb_id' => 603692,
            ],
        ];
    }

    /**
     * Authenticate a playlist request
     *
     * @param  string  $username
     * @param  string  $password
     * @return array|bool [Playlist|MergedPlaylist|CustomPlaylist|null, string $authMethod, string $username, string $password] or false on failure
     */
    public function authenticate($username, $password): array|bool
    {
        // empty() treats the string "0" as empty, which would reject a deliberately
        // saved Custom Password of "0" before it ever reaches the resolver below,
        // even though every other default-login consumer accepts that value (#1761).
        if (! filled($username) || ! filled($password)) {
            return false;
        }

        $playlist = null;
        $authMethod = 'none';
        $playlistAuthId = null;

        // Method 1: Try to authenticate using PlaylistAuth credentials
        $playlistAuth = PlaylistAuth::where('username', $username)
            ->where('password', $password)
            ->where('enabled', true)
            ->first();

        if ($playlistAuth && $playlistAuth->isExpired()) {
            $playlistAuth = null;
        }

        if ($playlistAuth) {
            $playlist = $playlistAuth->getAssignedModel();
            if ($playlist) {
                // Load necessary relationships for the playlist
                $playlist->load([
                    'user',
                ]);
                $authMethod = 'playlist_auth';
                $playlistAuthId = $playlistAuth->id;
            }
        }

        // Method 1b: Direct authentication with PlaylistAlias credentials
        // Only check if Method 1 didn't find a result
        if (! $playlist) {
            $alias = PlaylistAlias::where('username', $username)
                ->where('password', $password)
                ->with(['user', 'playlist', 'customPlaylist', 'mergedPlaylist'])
                ->first();

            if ($alias) {
                // If alias found but expired, fall through to Method 2
                if (! $alias->isExpired()) {
                    return [
                        $alias,
                        'alias_auth',
                        $username,
                        $password,
                    ];
                }
            }
        }

        // Method 2: Fall back to the owner's default login
        //      (username = playlist owner, password = playlist UUID or custom password, per playlist)
        if (! $playlist) {
            $playlist = app(PlaylistCredentialResolver::class)->resolveDefaultLogin($username, $password);
            if ($playlist instanceof PlaylistAlias) {
                $playlist->load(['playlist', 'customPlaylist', 'mergedPlaylist']);
            }
            if ($playlist) {
                $authMethod = 'owner_auth';
            }
        }

        return [
            $playlist,
            $authMethod,
            $username,
            $password,
            $playlistAuthId,
        ];
    }

    /**
     * Determine if the media flow proxy is enabled
     *
     * @return bool
     */
    public function mediaFlowProxyEnabled()
    {
        return Cache::remember(
            'mediaflow_proxy_enabled',
            now()->addSeconds(15),
            fn () => $this->getMediaFlowSettings()['mediaflow_proxy_url'] !== null
        );
    }

    /**
     * Get the media flow settings
     */
    public function getMediaFlowSettings(): array
    {
        // Get user preferences
        $userPreferences = app(GeneralSettings::class);
        $settings = [
            'mediaflow_proxy_url' => null,
            'mediaflow_proxy_port' => null,
            'mediaflow_proxy_password' => null,
            'mediaflow_proxy_user_agent' => null,
            'mediaflow_proxy_playlist_user_agent' => null,
            'mediaflow_proxy_rewrite_stream_urls' => false,
        ];
        try {
            $settings = [
                'mediaflow_proxy_url' => $userPreferences->mediaflow_proxy_url ?? $settings['mediaflow_proxy_url'],
                'mediaflow_proxy_port' => $userPreferences->mediaflow_proxy_port ?? $settings['mediaflow_proxy_port'],
                'mediaflow_proxy_password' => $userPreferences->mediaflow_proxy_password ?? $settings['mediaflow_proxy_password'],
                'mediaflow_proxy_user_agent' => $userPreferences->mediaflow_proxy_user_agent ?? $settings['mediaflow_proxy_user_agent'],
                'mediaflow_proxy_playlist_user_agent' => $userPreferences->mediaflow_proxy_playlist_user_agent ?? $settings['mediaflow_proxy_playlist_user_agent'],
                'mediaflow_proxy_rewrite_stream_urls' => $userPreferences->mediaflow_proxy_rewrite_stream_urls ?? $settings['mediaflow_proxy_rewrite_stream_urls'],
            ];
        } catch (Exception $e) {
            // Ignore
        }

        return $settings;
    }

    /**
     * Resolve exp_date for Xtream user_info based on the auth method used.
     * Xtream expects exp_date as a UNIX timestamp (seconds). Use "0" for no expiration.
     *
     * @param  mixed  $authRecord  PlaylistAuth|PlaylistAlias|Playlist|CustomPlaylist|MergedPlaylist
     */
    public function resolveXtreamExpDate($authRecord, string $authMethod, ?string $username, ?string $password): int
    {
        // PlaylistAuth login: authRecord is the assigned playlist model, so resolve by creds
        if ($authMethod === 'playlist_auth' && $username && $password) {
            $playlistAuth = PlaylistAuth::where('username', $username)
                ->where('password', $password)
                ->where('enabled', true)
                ->first();

            // If found, return the custom expiration timestamp
            return $playlistAuth?->expires_at?->timestamp ?? 0;
        }

        // Alias login
        if ($authMethod === 'alias_auth' && $authRecord instanceof PlaylistAlias) {
            return $authRecord?->expires_at?->timestamp ?? 0;
        }

        // Legacy (owner_auth) optional override
        if ($authMethod === 'owner_auth' && $username && $password) {
            $legacyOverride = PlaylistAuth::where('username', $username)
                ->where('password', $password)
                ->where('enabled', true)
                ->first();

            return $legacyOverride?->expires_at?->timestamp ?? 0;
        }

        // Default fallback
        return 0;
    }

    /**
     * Whether the request asks for catchup (timeshift) rather than the live stream: Xtream
     * timeshift_duration + timeshift_date (merged in by the /timeshift/ route) or the SIPTV/TiviMate
     * utc (+ lutc) query. These are exactly the requests generateTimeshiftUrl() rewrites.
     */
    public static function isTimeshiftRequest(?Request $request): bool
    {
        return $request !== null
            && ($request->filled('utc') || ($request->filled('timeshift_duration') && $request->filled('timeshift_date')));
    }

    /**
     * Generate a timeshift URL for a given stream.
     *
     * @param  Playlist|MergedPlaylist|CustomPlaylist|PlaylistAlias  $playlist
     */
    public static function generateTimeshiftUrl(Request $request, string $streamUrl, $playlist, ?Channel $channel = null): string
    {
        if (! self::isTimeshiftRequest($request)) {
            return $streamUrl;
        }

        // Xtream API sends timeshift_duration (minutes) and timeshift_date (YYYY-MM-DD:HH-MM-SS);
        // SIPTV/TiviMate sends utc/lutc as UNIX epochs (UTC)
        $xtreamTimeshiftPresent = $request->filled('timeshift_duration') && $request->filled('timeshift_date');

        // Use the portal/provider timezone (DST-aware). Resolve via the channel's own
        // originating playlist first: a catchup failover can swap in a channel from a
        // different provider than the credentials playlist, and the archive window must be
        // built using that provider's timezone, not the one the client authenticated against.
        // Custom/Merged/Alias playlists can likewise be composed of channels from several
        // different source playlists. Last resort UTC.
        $timezoneSource = $channel?->playlist ?? ($playlist instanceof Playlist ? $playlist : null);
        $providerTz = $timezoneSource?->server_timezone
            ?? $timezoneSource?->xtream_status['server_info']['timezone']
            ?? 'Etc/UTC';

        if ($xtreamTimeshiftPresent) {
            /* ── Timeshift SETUP (Xtream API → Xtream API format) ─────────────────── */
            $duration = (int) $request->get('timeshift_duration'); // Duration in minutes
            $date = $request->get('timeshift_date'); // Format: YYYY-MM-DD:HH-MM-SS

            // Convert Xtream API date format to timeshift URL format
            // Input: YYYY-MM-DD:HH-MM-SS, Output: YYYY-MM-DD:HH-MM
            if (preg_match('/^(\d{4})-(\d{2})-(\d{2}):(\d{2})-(\d{2})-(\d{2})$/', $date, $matches)) {
                $stamp = sprintf('%s-%s-%s:%s-%s', $matches[1], $matches[2], $matches[3], $matches[4], $matches[5]);
            } else {
                // If the format doesn't match expected pattern, try to clean it up
                $stamp = preg_replace('/[^\d\-:]/', '', $date);
                $stamp = preg_replace('/:(\d{2})$/', '', $stamp); // Remove seconds if present
            }

            // Convert from the app's configured timezone to the provider timezone.
            // Using config('app.timezone') keeps this consistent with how the unix-timestamp
            // path in XtreamStreamController formats the date (Carbon::createFromTimestamp uses
            // the PHP default timezone, which Laravel sets to config('app.timezone')).
            $startInstant = Carbon::createFromFormat('Y-m-d:H-i', $stamp, config('app.timezone', 'UTC'));
            $startEpoch = $startInstant->getTimestamp();
            $stamp = $startInstant->setTimezone($providerTz)->format('Y-m-d:H-i');

            $streamUrl = self::xtreamTimeshiftUrl($streamUrl, $duration, $stamp)
                ?? self::buildProviderCatchupUrl($channel, $streamUrl, $startEpoch, $duration * 60, now()->getTimestamp(), $providerTz)
                ?? $streamUrl;

            // Helpful debug for verification
            Log::debug(sprintf(
                '[TIMESHIFT-XTREAM] duration=%d date=%s converted_stamp=%s final_url=%s',
                $duration,
                $date,
                $stamp,
                $streamUrl
            ));
        } else {
            /* ── Timeshift SETUP (TiviMate → portal format) ───────────────────── */
            $utc = (int) $request->query('utc'); // programme start (UTC epoch)
            $lutc = (int) ($request->query('lutc') ?? time()); // “live” now (UTC epoch)

            // duration (minutes) from start → now; ceil avoids off-by-one near edges
            $offset = max(1, (int) ceil(max(0, $lutc - $utc) / 60));

            // Convert the absolute UTC epoch to the provider-local time string the timeshift URL expects
            $stamp = Carbon::createFromTimestampUTC($utc)
                ->setTimezone($providerTz)
                ->format('Y-m-d:H-i');

            $streamUrl = self::xtreamTimeshiftUrl($streamUrl, $offset, $stamp)
                ?? self::buildProviderCatchupUrl($channel, $streamUrl, $utc, max(0, $lutc - $utc), $lutc, $providerTz)
                ?? $streamUrl;

            // Helpful debug for verification
            Log::debug(sprintf(
                '[TIMESHIFT-M3U] utc=%d lutc=%d tz=%s start=%s offset(min)=%d final_url=%s',
                $utc,
                $lutc,
                $providerTz,
                $stamp,
                $offset,
                $streamUrl
            ));
        }

        return $streamUrl;
    }

    /**
     * Rewrite an Xtream live URL to its catchup URL:
     * `…://host/live/u/p/<id>.<ext>` >>> `…://host/timeshift/u/p/<minutes>/<stamp>/<id>.<ext>`.
     * Both catchup request styles use this form, which m3u-proxy recognises as catchup (not a
     * live stream) by its `/timeshift/` path. Null when the URL isn't Xtream-shaped.
     */
    private static function xtreamTimeshiftUrl(string $streamUrl, int $durationMinutes, string $stamp): ?string
    {
        if (! preg_match('~^(https?://[^/]+)/live/([^/]+)/([^/]+)/([^/]+)\.([^/]+)$~', $streamUrl, $m)) {
            return null;
        }

        [$_, $base, $user, $pass, $id, $ext] = $m;

        return sprintf('%s/timeshift/%s/%s/%d/%s/%s.%s', $base, $user, $pass, $durationMinutes, $stamp, $id, $ext);
    }

    /**
     * Build the catchup URL for an upstream that isn't itself an Xtream server, so has no
     * `/live/` URL to rewrite (e.g. plain M3U catch-up providers like EPGenius). Follows the
     * channel's own `catchup` mode and `catchup-source` template captured on import, the way
     * Kodi IPTV Simple does. Returns null when the channel has no usable catchup source.
     */
    private static function buildProviderCatchupUrl(?Channel $channel, string $streamUrl, int $startEpoch, int $durationSeconds, int $nowEpoch, string $timezone): ?string
    {
        $template = $channel ? self::resolveCatchupSourceTemplate($channel, $streamUrl) : null;

        return $template === null
            ? null
            : self::applyCatchupSourceTemplate($template, $startEpoch, $durationSeconds, $nowEpoch, $timezone);
    }

    /**
     * Resolve the catchup URL template for a channel from its `catchup` mode:
     * - default (or unrecognised): the `catchup-source` is the whole URL
     * - append: the `catchup-source` is appended to the stream URL
     * - shift/timeshift: the SIPTV `utc={utc}&lutc={lutc}` query is appended to the stream URL
     * - flussonic/flussonic-hls/flussonic-ts/fs: built from the Flussonic stream URL
     * - xc: built from the Xtream Codes stream URL
     *
     * A relative `catchup-source` (`?utc=...`) is always appended and an absolute one always
     * used as is, whatever the mode says, since neither is usable any other way.
     */
    private static function resolveCatchupSourceTemplate(Channel $channel, string $streamUrl): ?string
    {
        $mode = strtolower(trim((string) $channel->catchup));
        $source = trim((string) $channel->catchup_source);
        $isAbsoluteSource = preg_match('~^[a-z][a-z0-9+.-]*://~i', $source) === 1;

        return match ($mode) {
            'shift', 'timeshift' => $streamUrl.(str_contains($streamUrl, '?') ? '&' : '?').'utc={utc}&lutc={lutc}',
            'flussonic', 'flussonic-hls', 'flussonic-ts', 'fs' => self::flussonicCatchupSource($streamUrl, in_array($mode, ['flussonic-ts', 'fs'], true)),
            'xc' => self::xtreamCodesCatchupSource($streamUrl),
            default => match (true) {
                $source === '' => null,
                $isAbsoluteSource => $source,
                default => $streamUrl.$source,
            },
        };
    }

    /**
     * Flussonic catchup template from a stream URL, e.g.
     * `…/151/mpegts?token=t` >>> `…/151/timeshift_abs-${start}.ts?token=t`,
     * `…/325/index.m3u8` >>> `…/325/timeshift_rel-{offset:1}.m3u8`,
     * `…/325/mono.m3u8` >>> `…/325/mono-timeshift_rel-{offset:1}.m3u8`.
     */
    private static function flussonicCatchupSource(string $streamUrl, bool $isTsStream): ?string
    {
        if (preg_match('~^(https?://[^/]+)/(.*)/([^/]*)(mpegts|\.m3u8)(\?.+=.+)?$~', $streamUrl, $m)) {
            [$host, $channelId, $listType, $streamType, $query] = [$m[1], $m[2], $m[3], $m[4], $m[5] ?? ''];

            if ($streamType === 'mpegts') {
                return "{$host}/{$channelId}/timeshift_abs-\${start}.ts{$query}";
            }

            return $listType === 'index'
                ? "{$host}/{$channelId}/timeshift_rel-{offset:1}.m3u8{$query}"
                : "{$host}/{$channelId}/{$listType}-timeshift_rel-{offset:1}.m3u8{$query}";
        }

        // Flussonic serves a stream under any name after the channel id
        if (preg_match('~^(https?://[^/]+)/(.*)/([^?]*)(\?.+=.+)?$~', $streamUrl, $m)) {
            [$host, $channelId, $query] = [$m[1], $m[2], $m[4] ?? ''];

            return $isTsStream
                ? "{$host}/{$channelId}/timeshift_abs-\${start}.ts{$query}"
                : "{$host}/{$channelId}/timeshift_rel-{offset:1}.m3u8{$query}";
        }

        return null;
    }

    /**
     * Xtream Codes catchup template from a stream URL, e.g.
     * `…/live/u/p/1477.m3u8` (or `…/u/p/1477`) >>> `…/timeshift/u/p/{duration:60}/{Y}-{m}-{d}:{H}-{M}/1477.m3u8`.
     */
    private static function xtreamCodesCatchupSource(string $streamUrl): ?string
    {
        if (! preg_match('~^(https?://[^/]+)/(?:live/)?([^/]+)/([^/]+)/([^/.]+)(\.m3u8?)?$~', $streamUrl, $m)) {
            return null;
        }

        $extension = ($m[5] ?? '') !== '' ? $m[5] : '.ts';

        return "{$m[1]}/timeshift/{$m[2]}/{$m[3]}/{duration:60}/{Y}-{m}-{d}:{H}-{M}/{$m[4]}{$extension}";
    }

    /**
     * Fill a catchup URL template with the requested timeshift window, using the Kodi IPTV
     * Simple format specifiers (https://github.com/kodi-pvr/pvr.iptvsimple#catchup-format-specifiers):
     * - `{utc}` / `${start}`: programme start, `{utcend}` / `${end}`: start + duration,
     *   `{lutc}` / `${now}` / `${timestamp}`: now (all UNIX epochs)
     * - `{Y}` `{m}` `{d}` `{H}` `{M}` `{S}`: programme start parts, in the provider timezone
     * - `{utc:Y-m-d}`-style formats of any of the above timestamps
     * - `{duration}` / `${duration}`: duration in seconds, `${offset}`: seconds from start to now
     * - `{duration:X}` / `{offset:X}`: the same divided by X (e.g. `{duration:60}` for minutes)
     *
     * Bare `{start}`, `{end}`, `{now}`, `{timestamp}` and `{offset}` are also accepted.
     */
    private static function applyCatchupSourceTemplate(string $template, int $startEpoch, int $durationSeconds, int $nowEpoch, string $timezone): string
    {
        $endEpoch = $startEpoch + $durationSeconds;
        $offsetSeconds = max(0, $nowEpoch - $startEpoch);

        $timestamps = [
            'utc' => $startEpoch,
            'start' => $startEpoch,
            'utcend' => $endEpoch,
            'end' => $endEpoch,
            'lutc' => $nowEpoch,
            'now' => $nowEpoch,
            'timestamp' => $nowEpoch,
        ];

        $formatDate = static function (int $epoch, string $format) use ($timezone): string {
            $date = Carbon::createFromTimestamp($epoch, $timezone);

            return preg_replace_callback(
                '/[YmdHMS]/',
                static fn (array $m): string => $date->format(self::CATCHUP_DATE_SPECIFIERS[$m[0]]),
                $format
            );
        };

        // {Y}, {m}, ... (programme start)
        $template = preg_replace_callback(
            '/\{([YmdHMS])\}/',
            static fn (array $m): string => $formatDate($startEpoch, $m[1]),
            $template
        );

        // {utc:Y-m-d:H-M}, ${start:...}, {lutc:...}, ...
        $template = preg_replace_callback(
            '/\$?\{('.implode('|', array_keys($timestamps)).'):([^}]*)\}/',
            static fn (array $m): string => $formatDate($timestamps[$m[1]], $m[2]),
            $template
        );

        // {duration:60}, {offset:1}, ...
        $template = preg_replace_callback(
            '/\$?\{(duration|offset):(\d+)\}/',
            static function (array $m) use ($durationSeconds, $offsetSeconds): string {
                $divider = (int) $m[2];

                return $divider > 0
                    ? (string) intdiv($m[1] === 'duration' ? $durationSeconds : $offsetSeconds, $divider)
                    : $m[0];
            },
            $template
        );

        $replacements = [
            '{duration}' => $durationSeconds,
            '${duration}' => $durationSeconds,
            '{offset}' => $offsetSeconds,
            '${offset}' => $offsetSeconds,
        ];
        foreach ($timestamps as $token => $value) {
            $replacements['{'.$token.'}'] = $value;
            $replacements['${'.$token.'}'] = $value;
        }

        return strtr($template, $replacements);
    }

    public static function getOutputTogglesSchema(): array
    {
        return [
            Fieldset::make(__('Enabled output types'))
                ->columns(4)
                ->schema([
                    Toggle::make('hdhr_enabled')
                        ->label(__('HDHR'))
                        ->default(true),
                    Toggle::make('m3u_enabled')
                        ->label(__('M3U'))
                        ->default(true),
                    Toggle::make('xapi_enabled')
                        ->label(__('Xtream API'))
                        ->default(true),
                    Toggle::make('xmltv_enabled')
                        ->label(__('XMLTV (EPG)'))
                        ->default(true),
                ]),
        ];
    }

    /**
     * Get the schema for adding items to a custom playlist.
     */
    public static function getAddToPlaylistSchema(string $type = 'channel'): array
    {
        $isSeries = $type === 'series';
        $itemLabel = $isSeries ? 'series' : 'channel(s)';
        $groupLabel = $isSeries ? 'Category' : 'Group';
        $tagFunction = $isSeries ? 'categoryTags' : 'groupTags';

        return [
            Select::make('playlist')
                ->required()
                ->live()
                ->label('Custom Playlist')
                ->helperText("Select the custom playlist you would like to add the selected $itemLabel to.")
                ->options(CustomPlaylist::where(['user_id' => auth()->id()])->get(['name', 'id'])->pluck('name', 'id'))
                ->afterStateUpdated(function (Set $set) {
                    $set('category', null);
                    $set('mode', 'select');
                })
                ->searchable(),

            Radio::make('mode')
                ->label("$groupLabel Selection")
                ->default('select')
                ->options([
                    'select' => "Select Existing $groupLabel",
                    'create' => "Create New $groupLabel",
                    'original' => "Use Original Item $groupLabel",
                ])
                ->live()
                ->visible(fn (Get $get) => (bool) $get('playlist')),

            Select::make('category')
                ->label("Select $groupLabel")
                ->native(false)
                ->placeholder("Select a $groupLabel")
                ->required(fn (Get $get) => $get('mode') === 'select')
                ->visible(fn (Get $get) => $get('playlist') && $get('mode') === 'select')
                ->options(function (Get $get) use ($tagFunction) {
                    $customList = CustomPlaylist::find($get('playlist'));

                    if (! $customList) {
                        return [];
                    }

                    return $customList->$tagFunction()->get()
                        ->mapWithKeys(fn ($tag) => [$tag->getAttributeValue('name') => $tag->getAttributeValue('name')])
                        ->toArray();
                })
                ->searchable(),

            TextInput::make('new_category')
                ->label("New $groupLabel Name")
                ->required(fn (Get $get) => $get('mode') === 'create')
                ->visible(fn (Get $get) => $get('playlist') && $get('mode') === 'create'),
        ];
    }

    /**
     * Resolve the CustomPlaylist relation, tag, and pivot metadata for a given item type.
     * Centralizes the isSeries/relation/tagType/pivot resolution duplicated across the
     * custom-playlist add/detach/sync jobs.
     *
     * @return array{isSeries: bool, relation: string, syncRelation: string, tagFunction: string, tagType: string, itemModel: string, pivotTable: string, pivotForeignKey: string, pivotRelatedKey: string}
     */
    public static function resolveCustomPlaylistRelationMeta(CustomPlaylist $playlist, string $type = 'channel'): array
    {
        $isSeries = $type === 'series';
        $relation = $isSeries ? 'series' : 'channels';
        $tagFunction = $isSeries ? 'categoryTags' : 'groupTags';
        $tagType = $isSeries ? $playlist->uuid.'-category' : $playlist->uuid;
        $itemModel = $isSeries ? Series::class : Channel::class;

        $relationInstance = $playlist->$relation();

        return [
            'isSeries' => $isSeries,
            'relation' => $relation,
            'syncRelation' => $relation,
            'tagFunction' => $tagFunction,
            'tagType' => $tagType,
            'itemModel' => $itemModel,
            'pivotTable' => $relationInstance->getTable(),
            'pivotForeignKey' => $relationInstance->getForeignPivotKeyName(),
            'pivotRelatedKey' => $relationInstance->getRelatedPivotKeyName(),
        ];
    }

    /**
     * Resolve (creating if needed) the shared tag for 'select'/'create' mode form data,
     * attaching it to the playlist. Returns null for 'original' mode (or when no tag name
     * was given), signaling the caller to resolve a tag per item from each item's own
     * group/category name instead of a single shared tag for the whole operation.
     *
     * @param  array<string, mixed>  $data
     */
    public static function resolveSharedTagForMode(CustomPlaylist $playlist, array $data, string $tagType): ?Tag
    {
        $mode = $data['mode'] ?? 'select';
        $tagName = match ($mode) {
            'select' => $data['category'] ?? null,
            'create' => $data['new_category'] ?? null,
            default => null,
        };

        if ($mode === 'original' || $tagName === null || trim((string) $tagName) === '') {
            return null;
        }

        $tag = Tag::findOrCreate($tagName, $tagType);
        $playlist->attachTag($tag);

        return $tag;
    }

    /**
     * Retag a set of items with a single tag using set-based SQL, without hydrating any
     * models. Removes any existing tag of the playlist's tag type from the given items
     * first, so each item keeps at most one group/category tag per custom playlist.
     *
     * @param  array<string, mixed>  $meta  From resolveCustomPlaylistRelationMeta()
     * @param  array<int>  $playlistTagIds  All tag IDs of the playlist's tag type
     * @param  array<int>  $itemIds
     */
    public static function retagItems(array $meta, array $playlistTagIds, Tag $tag, array $itemIds): void
    {
        if (empty($itemIds)) {
            return;
        }

        DB::table('taggables')
            ->where('taggable_type', $meta['itemModel'])
            ->whereIn('taggable_id', $itemIds)
            ->whereIn('tag_id', $playlistTagIds)
            ->delete();

        DB::table('taggables')->insertOrIgnore(
            array_map(fn (int $id): array => [
                'tag_id' => $tag->id,
                'taggable_id' => $id,
                'taggable_type' => $meta['itemModel'],
            ], $itemIds)
        );
    }

    /**
     * Pluck the primary keys of a Filament bulk-action selection without hydrating
     * models, dropping the table's sort clauses and column selects (eager-load
     * aggregates, tag-sort joins) so a "select all" over 100k+ rows stays fast
     * during the request.
     *
     * @return array<int>
     */
    public static function selectedRecordIds(Builder $recordsQuery): array
    {
        $keyName = $recordsQuery->getModel()->getQualifiedKeyName();

        return $recordsQuery
            ->reorder()
            ->select($keyName)
            ->toBase()
            ->pluck($keyName)
            ->all();
    }

    /**
     * Apply a column update to every record in a Filament bulk-action selection,
     * in batches of selected IDs so a "select all" over 100k+ rows never hydrates
     * models. This is a query update, so model events do not fire; actions that
     * rely on observers must update records individually instead.
     *
     * @param  array<string, mixed>  $values
     * @param  (Closure(Builder): mixed)|null  $scope  Extra constraints applied to each batch.
     * @return int The number of rows updated.
     */
    public static function updateSelectedRecords(Builder $recordsQuery, array $values, ?Closure $scope = null): int
    {
        $model = $recordsQuery->getModel();
        $updated = 0;

        foreach (array_chunk(self::selectedRecordIds($recordsQuery), 100) as $ids) {
            $updated += $model->newQuery()
                ->whereKey($ids)
                ->when($scope, fn (Builder $query) => $scope($query))
                ->update($values);
        }

        return $updated;
    }

    /**
     * Hydrate the records in a Filament bulk-action selection lazily, one batch
     * of selected IDs at a time. For actions that must update records one by one
     * so model events fire; plain column updates should use updateSelectedRecords().
     *
     * @param  (Closure(Builder): mixed)|null  $scope  Extra constraints applied to each batch.
     * @return LazyCollection<int, Model>
     */
    public static function lazySelectedRecords(Builder $recordsQuery, ?Closure $scope = null, int $chunkSize = 100): LazyCollection
    {
        $model = $recordsQuery->getModel();
        $ids = self::selectedRecordIds($recordsQuery);

        return LazyCollection::make(function () use ($model, $ids, $scope, $chunkSize) {
            foreach (array_chunk($ids, $chunkSize) as $chunk) {
                $records = $model->newQuery()
                    ->whereKey($chunk)
                    ->when($scope, fn (Builder $query) => $scope($query))
                    ->get();

                foreach ($records as $record) {
                    yield $record;
                }
            }
        });
    }

    /**
     * Broadcast a notification about a queued custom playlist operation to the user
     * and persist it to their database notifications. The database copy can carry a
     * more detailed body (e.g. an exception message) than the transient broadcast.
     */
    public static function notifyCustomPlaylistOperation(int $userId, bool $success, string $title, string $body, ?string $databaseBody = null): void
    {
        $user = User::find($userId);
        if (! $user) {
            return;
        }

        Notification::make()
            ->status($success ? 'success' : 'danger')
            ->title($title)
            ->body($body)
            ->broadcast($user);

        Notification::make()
            ->status($success ? 'success' : 'danger')
            ->title($title)
            ->body($databaseBody ?? $body)
            ->sendToDatabase($user);
    }

    /**
     * Fan custom playlist chunk jobs out as a parallel Bus::batch() on the import
     * queue (same pattern as ProcessChannelScrubber). allowFailures() keeps one
     * failed chunk from cancelling the rest of the batch, so the user is notified
     * exactly once, from finally(), after every chunk has run: then() only fires
     * when every job succeeds (a permanently failed chunk keeps pending_jobs from
     * ever reaching 0, so then() would never fire), and catch() fires on the first
     * failure while other chunks are still running, which would misreport a
     * partially-successful batch as a total failure. Chunk jobs must be
     * idempotent and conflict-safe, since they run concurrently across workers.
     *
     * @param  array<int, AddItemsToCustomPlaylistChunk|DetachItemsFromCustomPlaylistChunk>  $chunkJobs
     */
    public static function dispatchCustomPlaylistBatch(
        array $chunkJobs,
        string $batchName,
        int $userId,
        string $completedTitle,
        string $completedBody,
        string $failedTitle,
        ?object $handOff = null,
    ): void {
        if ($chunkJobs === []) {
            self::notifyCustomPlaylistOperation($userId, true, $completedTitle, $completedBody);

            return;
        }

        // The Rust worker runs the chunks in place of the batch (when $handOff, the job
        // building them, runs on a queue worker); App\Jobs\RustWorker\CustomPlaylistItemsProcessed
        // sends the batch's notification
        $rustWorker = app(RustWorker::class);
        if ($handOff !== null && $rustWorker->canHandOff($handOff)) {
            $first = $chunkJobs[0];
            $playlist = CustomPlaylist::find($first->customPlaylistId);
            $meta = $playlist ? self::resolveCustomPlaylistRelationMeta($playlist, $first->type) : null;
            $rustWorker->push('custom-playlist.items', [
                'options' => [
                    'chunks' => array_map(fn (AddItemsToCustomPlaylistChunk|DetachItemsFromCustomPlaylistChunk $chunk): array => [
                        'kind' => $chunk instanceof DetachItemsFromCustomPlaylistChunk ? 'detach' : 'add',
                        'custom_playlist_id' => $chunk->customPlaylistId,
                        'item_ids' => array_values(array_map('intval', $chunk->itemIds)),
                        'tag_id' => $chunk instanceof AddItemsToCustomPlaylistChunk ? $chunk->tagId : null,
                        'type' => $chunk->type,
                    ], $chunkJobs),
                    'playlist_tag_ids' => $playlist && $meta ? $playlist->{$meta['tagFunction']}()->pluck('tags.id')->map(fn (mixed $id): int => (int) $id)->all() : [],
                    'batch_concurrency' => (int) config('horizon.defaults.m3u-editor-queue.maxProcesses', 12),
                ],
                'context' => compact('userId', 'completedTitle', 'completedBody', 'failedTitle'),
            ]);

            return;
        }

        Bus::batch($chunkJobs)
            ->name($batchName)
            ->onQueue('import')
            ->allowFailures()
            ->catch(function (Batch $batch, Throwable $e): void {
                Log::error("Custom playlist batch [{$batch->id}] chunk failed: {$e->getMessage()}");
            })
            ->finally(fn (Batch $batch) => self::finishCustomPlaylistBatch($userId, $batch->failedJobs, $batch->totalJobs, $completedTitle, $completedBody, $failedTitle))
            ->dispatch();
    }

    /**
     * The custom playlist batch's notification once every chunk ran (also sent by
     * App\Jobs\RustWorker\CustomPlaylistItemsProcessed).
     */
    public static function finishCustomPlaylistBatch(int $userId, int $failed, int $total, string $completedTitle, string $completedBody, string $failedTitle): void
    {
        if ($failed > 0) {
            self::notifyCustomPlaylistOperation(
                userId: $userId,
                success: false,
                title: $failedTitle,
                body: __('Please view your notifications for details.'),
                databaseBody: __(':failed of :total chunks failed to process. Check the logs for details.', [
                    'failed' => $failed,
                    'total' => $total,
                ]),
            );

            return;
        }

        self::notifyCustomPlaylistOperation($userId, true, $completedTitle, $completedBody);
    }

    /**
     * Get the form schema for the "Merge Same ID" action.
     */
    public static function getMergeFormSchema(string $contentType = 'live'): array
    {
        $isVod = $contentType === 'vod';
        $isSeries = $contentType === 'series';

        $sourceSchema = [
            Select::make('playlist_id')
                ->required()
                ->columnSpanFull()
                ->label('Preferred Playlist')
                ->options(Playlist::where('user_id', auth()->id())->pluck('name', 'id'))
                ->live()
                ->searchable()
                ->helperText('Select a playlist to prioritize as the master during the merge process.'),
            Repeater::make('failover_playlists')
                ->label('')
                ->helperText('Select one or more playlists to use as failover source(s).')
                ->reorderable()
                ->reorderableWithButtons()
                ->orderColumn('sort')
                ->simple(
                    Select::make('playlist_failover_id')
                        ->label('Failover Playlists')
                        ->options(Playlist::where('user_id', auth()->id())->pluck('name', 'id'))
                        ->searchable()
                        ->required()
                )
                ->distinct()
                ->columns(1)
                ->addActionLabel('Add failover playlist')
                ->columnSpanFull()
                ->minItems(1)
                ->defaultItems(1),
        ];

        if ($isVod) {
            $sourceSchema[] = Select::make('merge_key')
                ->label('Merge key')
                ->options([
                    'stream_id' => 'Stream ID',
                    'tmdb_id' => 'TMDB ID',
                ])
                ->default('stream_id')
                ->required()
                ->helperText('Use TMDB ID to merge the same movie across providers when stream IDs differ. Entries without a TMDB ID are skipped.');
        }

        $behaviorSchema = [
            Toggle::make('deactivate_failover_channels')
                ->label($isSeries ? 'Deactivate Failover Episodes' : 'Deactivate Failover Channels')
                ->helperText($isSeries
                    ? 'When enabled, episodes that become failovers will be automatically disabled.'
                    : 'When enabled, channels that become failovers will be automatically disabled.'
                )
                ->default(false),
            Toggle::make('force_complete_remerge')
                ->label('Force complete re-merge')
                ->helperText('Re-evaluate ALL existing failover relationships, not just unmerged channels.')
                ->default(false),
        ];

        if (! $isVod && ! $isSeries) {
            array_splice($behaviorSchema, 0, 0, [
                Toggle::make('by_resolution')
                    ->label('Order by Resolution')
                    ->live()
                    ->helperText('⚠️ IPTV WARNING: This will analyze each stream to determine resolution, which may cause rate limiting or blocking with IPTV providers. Only enable if your provider allows stream analysis.')
                    ->default(false),
            ]);

            $behaviorSchema[] = Toggle::make('prefer_catchup_as_primary')
                ->label('Prefer catch-up channels as primary')
                ->helperText('When enabled, catch-up channels will be selected as the master when available.')
                ->default(false);
            $behaviorSchema[] = Toggle::make('exclude_disabled_groups')
                ->label('Exclude disabled groups from master selection')
                ->helperText('Channels from disabled groups will never be selected as master.')
                ->default(false);
        }

        $schema = [
            Fieldset::make('Merge source configuration')
                ->schema($sourceSchema)
                ->columnSpanFull(),
            Fieldset::make('Merge behavior')
                ->schema($behaviorSchema)
                ->columns(2)
                ->columnSpanFull(),
        ];

        if (! $isVod && ! $isSeries) {
            $schema[] = Fieldset::make(__('Fallback matching for channels without IDs'))
                ->schema([
                    Toggle::make('fallback_name_matching_enabled')
                        ->label(__('Enable name or alias fallback'))
                        ->live()
                        ->helperText(__('Only channels without a usable stream ID are matched by name or alias. Quality labels such as HD, FHD, UHD and 4K are not removed automatically to avoid merging SD and HD variants by accident.'))
                        ->default(false),
                    Select::make('fallback_name_matching_mode')
                        ->label(__('Fallback match mode'))
                        ->options([
                            'normalized_name' => __('Exact normalized name only'),
                            'alias_rules' => __('Alias rules only'),
                            'normalized_name_and_alias_rules' => __('Normalized name and alias rules'),
                        ])
                        ->default('normalized_name')
                        ->visible(fn (Get $get): bool => (bool) $get('fallback_name_matching_enabled')),
                    Repeater::make('fallback_alias_rules')
                        ->label(__('Fallback alias groups'))
                        ->helperText(__('Add aliases that should deliberately merge together. Duplicate aliases across groups are ignored to avoid bridging groups.'))
                        ->schema([
                            TextInput::make('label')
                                ->label(__('Group label'))
                                ->placeholder('e.g. "BBC One variants"')
                                ->required(),
                            TagsInput::make('aliases')
                                ->label(__('Aliases'))
                                ->placeholder('e.g. "BBC One, BBC 1, BBC1, BBC One HD"')
                                ->splitKeys(['Tab', 'Return', ',']),
                        ])
                        ->columns(2)
                        ->columnSpanFull()
                        ->defaultItems(0)
                        ->visible(fn (Get $get): bool => (bool) $get('fallback_name_matching_enabled')),
                ])
                ->columns(2)
                ->columnSpanFull();
        }

        $priorityAttributeOptions = $isVod
            ? [
                'playlist_priority' => '📋 Playlist Priority (from failover list order)',
                'codec' => '🎬 Codec Preference (HEVC/H264)',
                'keyword_match' => '🏷️ Keyword Match',
            ]
            : [
                'playlist_priority' => '📋 Playlist Priority (from failover list order)',
                'group_priority' => '📁 Group Priority (from weights above)',
                'catchup_support' => '⏪ Catch-up/Replay Support',
                'resolution' => '📺 Resolution (requires stream analysis)',
                'codec' => '🎬 Codec Preference (HEVC/H264)',
                'keyword_match' => '🏷️ Keyword Match',
            ];

        $advancedSchema = [
            Select::make('prefer_codec')
                ->label('Preferred Codec')
                ->options([
                    'hevc' => 'HEVC / H.265 (smaller file size)',
                    'h264' => 'H.264 / AVC (better compatibility)',
                ])
                ->placeholder('No preference')
                ->helperText('Prioritize channels with a specific video codec.'),
            TagsInput::make('priority_keywords')
                ->label('Priority Keywords')
                ->placeholder('Add keyword...')
                ->helperText('Channels with these keywords in their name will be prioritized (e.g., "RAW", "LOCAL", "HD").')
                ->splitKeys(['Tab', 'Return']),
            Repeater::make('group_priorities')
                ->label('Group Priority Weights')
                ->helperText('Assign priority weights to specific groups. Higher weight = more preferred as master. Leave empty for default behavior.')
                ->visible(! $isVod)
                ->columnSpanFull()
                ->columns(2)
                ->schema([
                    Select::make('group_id')
                        ->label('Group')
                        ->options(fn () => Group::query()
                            ->with(['playlist'])
                            ->where(['user_id' => auth()->id(), 'type' => 'live'])
                            ->get(['name', 'id', 'playlist_id'])
                            ->transform(fn ($group) => [
                                'id' => $group->id,
                                'name' => $group->name.' ('.$group->playlist->name.')',
                            ])->pluck('name', 'id')
                        )
                        ->searchable()
                        ->required(),
                    TextInput::make('weight')
                        ->label('Weight')
                        ->numeric()
                        ->default(100)
                        ->minValue(1)
                        ->maxValue(1000)
                        ->helperText('1-1000, higher = more preferred')
                        ->required(),
                ])
                ->reorderable()
                ->reorderableWithButtons()
                ->addActionLabel('Add group priority')
                ->defaultItems(0)
                ->dehydrateStateUsing(function ($state) {
                    if (is_array($state) && ! empty($state)) {
                        $formatted = [];
                        foreach ($state as $item) {
                            if (is_array($item) && isset($item['weight'])) {
                                $groupId = $item['group_id'] ?? null;
                                if (! $groupId) {
                                    continue;
                                }
                                $formatted[] = [
                                    'group_id' => $groupId,
                                    'weight' => (int) $item['weight'],
                                ];
                            }
                        }

                        return $formatted;
                    }

                    return [];
                }),
            Repeater::make('priority_attributes')
                ->label('Priority Order')
                ->helperText('Drag to reorder priority attributes. First attribute has highest priority. Leave empty for default order.')
                ->columnSpanFull()
                ->simple(
                    Select::make('attribute')
                        ->options($priorityAttributeOptions)
                        ->required()
                )
                ->reorderable()
                ->reorderableWithDragAndDrop()
                ->distinct()
                ->addActionLabel('Add priority attribute')
                ->defaultItems(0)
                ->afterStateHydrated(function ($component, $state) {
                    if (is_array($state) && ! empty($state)) {
                        $formatted = [];
                        foreach ($state as $item) {
                            if (is_string($item)) {
                                $formatted[] = ['attribute' => $item];
                            } elseif (is_array($item) && isset($item['attribute'])) {
                                $formatted[] = $item;
                            }
                        }
                        $component->state($formatted);
                    }
                }),
        ];

        if (! $isSeries) {
            $schema[] = Fieldset::make('Advanced Priority Scoring (optional)')
                ->schema($advancedSchema)
                ->columns(2)
                ->columnSpanFull();
        }

        return $schema;
    }

    /**
     * Build the weighted config array from merge form data.
     */
    public static function buildMergeWeightedConfig(array $data): ?array
    {
        $groupPriorities = $data['group_priorities'] ?? [];
        $priorityAttributes = collect($data['priority_attributes'] ?? [])
            ->pluck('attribute')
            ->filter()
            ->values()
            ->toArray();

        if (! empty($data['priority_keywords']) || ! empty($data['prefer_codec']) || ($data['exclude_disabled_groups'] ?? false) || ! empty($groupPriorities) || ! empty($priorityAttributes)) {
            return [
                'priority_keywords' => $data['priority_keywords'] ?? [],
                'prefer_codec' => $data['prefer_codec'] ?? null,
                'exclude_disabled_groups' => $data['exclude_disabled_groups'] ?? false,
                'group_priorities' => $groupPriorities,
                'priority_attributes' => $priorityAttributes,
            ];
        }

        return null;
    }

    /**
     * Build the fallback merge config array from merge form data.
     *
     * @return array<string, mixed>|null
     */
    public static function buildMergeFallbackConfig(array $data): ?array
    {
        if (! ($data['fallback_name_matching_enabled'] ?? false)) {
            return null;
        }

        return [
            'enabled' => true,
            'mode' => $data['fallback_name_matching_mode'] ?? 'normalized_name',
            'alias_rules' => $data['fallback_alias_rules'] ?? [],
        ];
    }

    /**
     * Get the "Merge Same ID" action.
     *
     * @param  bool  $groupScoped  Whether this action operates on a single group (receives $record as Group)
     */
    public static function getMergeAction(bool $groupScoped = false, string $contentType = 'live'): Action
    {
        $action = Action::make('merge')
            ->label($contentType === 'series' ? __('Merge Series') : 'Merge Same ID')
            ->schema(self::getMergeFormSchema($contentType))
            ->requiresConfirmation()
            ->icon('heroicon-o-arrows-pointing-in')
            ->modalIcon('heroicon-o-arrows-pointing-in')
            ->modalWidth(Width::FourExtraLarge)
            ->modalSubmitActionLabel('Merge now');

        if ($groupScoped) {
            $action
                ->modalDescription('Merge all channels with the same ID in this group into a single channel with failover.')
                ->action(function (Group $record, array $data) use ($contentType): void {
                    app('Illuminate\Contracts\Bus\Dispatcher')
                        ->dispatch(new MergeChannels(
                            user: auth()->user(),
                            playlists: collect($data['failover_playlists']),
                            playlistId: $data['playlist_id'],
                            checkResolution: $data['by_resolution'] ?? false,
                            deactivateFailoverChannels: $data['deactivate_failover_channels'] ?? false,
                            forceCompleteRemerge: $data['force_complete_remerge'] ?? false,
                            preferCatchupAsPrimary: $data['prefer_catchup_as_primary'] ?? false,
                            groupId: $record->id,
                            weightedConfig: self::buildMergeWeightedConfig($data),
                            fallbackMergeConfig: self::buildMergeFallbackConfig($data),
                            contentType: $contentType,
                            mergeKey: $data['merge_key'] ?? 'stream_id',
                        ));
                });
        } else {
            $action
                ->modalDescription($contentType === 'series'
                    ? __('Link the same series across playlists, then link their episodes as failovers. Series are matched by TMDB ID (or TVDB ID when TMDB is missing), and episodes by TMDB ID or season and episode number.')
                    : 'Merge all channels with the same ID into a single channel with failover.'
                )
                ->action(function (array $data) use ($contentType): void {
                    $job = $contentType === 'series'
                        ? new MergeEpisodes(
                            user: auth()->user(),
                            playlists: collect($data['failover_playlists']),
                            playlistId: $data['playlist_id'],
                            deactivateFailoverEpisodes: $data['deactivate_failover_channels'] ?? false,
                            forceCompleteRemerge: $data['force_complete_remerge'] ?? false,
                        )
                        : new MergeChannels(
                            user: auth()->user(),
                            playlists: collect($data['failover_playlists']),
                            playlistId: $data['playlist_id'],
                            checkResolution: $data['by_resolution'] ?? false,
                            deactivateFailoverChannels: $data['deactivate_failover_channels'] ?? false,
                            forceCompleteRemerge: $data['force_complete_remerge'] ?? false,
                            preferCatchupAsPrimary: $data['prefer_catchup_as_primary'] ?? false,
                            weightedConfig: self::buildMergeWeightedConfig($data),
                            fallbackMergeConfig: self::buildMergeFallbackConfig($data),
                            contentType: $contentType,
                            mergeKey: $data['merge_key'] ?? 'stream_id',
                        );

                    app('Illuminate\Contracts\Bus\Dispatcher')->dispatch($job);
                });
        }

        return $action;
    }

    /**
     * Get the "Unmerge Same ID" action.
     *
     * @param  bool  $groupScoped  Whether this action operates on a single group (receives $record as Group)
     */
    public static function getUnmergeAction(bool $groupScoped = false, string $contentType = 'live'): Action
    {
        $isSeries = $contentType === 'series';

        $action = Action::make('unmerge')
            ->label($isSeries ? __('Unmerge Series') : 'Unmerge Same ID')
            ->requiresConfirmation()
            ->icon('heroicon-o-arrows-pointing-out')
            ->color('warning')
            ->modalIcon('heroicon-o-arrows-pointing-out')
            ->modalSubmitActionLabel('Unmerge now');

        if ($groupScoped) {
            $action
                ->schema([
                    Toggle::make('reactivate_channels')
                        ->label('Reactivate disabled channels')
                        ->helperText('Enable channels that were previously disabled during merge.')
                        ->default(false),
                ])
                ->modalDescription('Unmerge all channels with the same ID in this group, removing all failover relationships.')
                ->action(function (Group $record, array $data): void {
                    app(Dispatcher::class)
                        ->dispatch(new UnmergeChannels(
                            user: auth()->user(),
                            groupId: $record->id,
                            reactivateChannels: $data['reactivate_channels'] ?? false,
                        ));
                });
        } else {
            $action
                ->schema([
                    Select::make('playlist_id')
                        ->label($isSeries ? 'Unmerge Playlist Episodes' : 'Unmerge Playlist')
                        ->options(Playlist::where('user_id', auth()->id())->pluck('name', 'id'))
                        ->live()
                        ->searchable()
                        ->helperText($isSeries
                            ? 'Playlist to unmerge episodes from (or leave empty to unmerge all).'
                            : 'Playlist to unmerge channels from (or leave empty to unmerge all).'
                        ),
                    Toggle::make('reactivate_channels')
                        ->label($isSeries ? 'Reactivate disabled episodes' : 'Reactivate disabled channels')
                        ->helperText($isSeries
                            ? 'Enable episodes that were previously disabled during merge.'
                            : 'Enable channels that were previously disabled during merge.'
                        )
                        ->default(false),
                ])
                ->modalDescription($isSeries
                    ? __('Unmerge all series and episodes, removing all failover relationships.')
                    : 'Unmerge all channels with the same ID, removing all failover relationships.'
                )
                ->action(function (array $data) use ($isSeries): void {
                    $job = $isSeries
                        ? new UnmergeEpisodes(
                            user: auth()->user(),
                            playlistId: $data['playlist_id'] ?? null,
                            reactivateEpisodes: $data['reactivate_channels'] ?? false,
                        )
                        : new UnmergeChannels(
                            user: auth()->user(),
                            playlistId: $data['playlist_id'] ?? null,
                            reactivateChannels: $data['reactivate_channels'] ?? false,
                        );

                    app(Dispatcher::class)->dispatch($job);
                });
        }

        return $action;
    }

    /**
     * Get the BulkAction for adding items to a custom playlist via a background job.
     *
     * Dispatches a queued job to avoid HTTP timeouts on large selections, and fetches only
     * the selected record IDs (not hydrated models) to keep the request itself cheap.
     */
    public static function getAddToPlaylistBulkAction(string $name = 'add', string $type = 'channel'): BulkAction
    {
        return BulkAction::make($name)
            ->label('Add to Custom Playlist')
            ->schema(self::getAddToPlaylistSchema($type))
            ->fetchSelectedRecords(false)
            ->action(function (Builder $recordsQuery, array $data) use ($type): void {
                AddItemsToCustomPlaylist::dispatch(
                    userId: auth()->id(),
                    itemIds: self::selectedRecordIds($recordsQuery),
                    customPlaylistId: (int) $data['playlist'],
                    data: $data,
                    type: $type,
                );

                Notification::make()
                    ->info()
                    ->title(__('Adding items to custom playlist'))
                    ->body(__('The selected items are being added to the chosen custom playlist in the background. You will be notified when complete.'))
                    ->send();
            })
            ->deselectRecordsAfterCompletion()
            ->requiresConfirmation()
            ->icon('heroicon-o-play')
            ->modalIcon('heroicon-o-play')
            ->modalDescription('Add the selected item(s) to the chosen custom playlist.')
            ->modalSubmitActionLabel('Add now');
    }

    /**
     * Get the Action for adding an item to a custom playlist via a background job.
     */
    public static function getAddToPlaylistAction(string $name = 'add', string $type = 'channel'): Action
    {
        return Action::make($name)
            ->label('Add to Custom Playlist')
            ->schema(self::getAddToPlaylistSchema($type))
            ->action(function ($record, array $data) use ($type): void {
                AddItemsToCustomPlaylist::dispatch(
                    userId: auth()->id(),
                    itemIds: [$record->id],
                    customPlaylistId: (int) $data['playlist'],
                    data: $data,
                    type: $type,
                );

                Notification::make()
                    ->info()
                    ->title(__('Adding items to custom playlist'))
                    ->body(__('The selected item is being added to the chosen custom playlist in the background. You will be notified when complete.'))
                    ->send();
            })
            ->requiresConfirmation()
            ->icon('heroicon-o-play')
            ->modalIcon('heroicon-o-play')
            ->modalDescription('Add the items to the chosen custom playlist.')
            ->modalSubmitActionLabel('Add now');
    }

    /**
     * Get the BulkAction for adding entire groups/categories to a custom playlist via a background job.
     *
     * Use this instead of getAddToPlaylistBulkAction when records are Group or Category models,
     * as it dispatches a queued job to avoid HTTP timeouts on large datasets and correctly
     * resolves the group's display name for 'original' mode.
     */
    public static function getAddGroupsToPlaylistBulkAction(string $name = 'add', string $type = 'channel'): BulkAction
    {
        return BulkAction::make($name)
            ->label('Add to Custom Playlist')
            ->schema(self::getAddToPlaylistSchema($type))
            ->action(function (Collection $records, array $data) use ($type): void {
                AddGroupsToCustomPlaylist::dispatch(
                    userId: auth()->id(),
                    groupIds: $records->pluck('id')->all(),
                    customPlaylistId: (int) $data['playlist'],
                    data: $data,
                    type: $type,
                );

                Notification::make()
                    ->info()
                    ->title(__('Adding items to custom playlist'))
                    ->body(__('The selected items are being added to the chosen custom playlist in the background. You will be notified when complete.'))
                    ->send();
            })
            ->deselectRecordsAfterCompletion()
            ->requiresConfirmation()
            ->icon('heroicon-o-play')
            ->modalIcon('heroicon-o-play')
            ->modalDescription('Add the selected item(s) to the chosen custom playlist.')
            ->modalSubmitActionLabel('Add now');
    }

    /**
     * Get the Action for adding an entire group/category to a custom playlist via a background job.
     *
     * Use this instead of getAddToPlaylistAction when the record is a Group or Category model,
     * as it dispatches a queued job to avoid HTTP timeouts on large datasets and correctly
     * resolves the group's display name for 'original' mode.
     */
    public static function getAddGroupsToPlaylistAction(string $name = 'add', string $type = 'channel'): Action
    {
        return Action::make($name)
            ->label('Add to Custom Playlist')
            ->schema(self::getAddToPlaylistSchema($type))
            ->action(function ($record, array $data) use ($type): void {
                AddGroupsToCustomPlaylist::dispatch(
                    userId: auth()->id(),
                    groupIds: [$record->id],
                    customPlaylistId: (int) $data['playlist'],
                    data: $data,
                    type: $type,
                );

                Notification::make()
                    ->info()
                    ->title(__('Adding items to custom playlist'))
                    ->body(__('The selected items are being added to the chosen custom playlist in the background. You will be notified when complete.'))
                    ->send();
            })
            ->requiresConfirmation()
            ->icon('heroicon-o-play')
            ->modalIcon('heroicon-o-play')
            ->modalDescription('Add the items to the chosen custom playlist.')
            ->modalSubmitActionLabel('Add now');
    }

    /**
     * Schema for the Add-to-Bouquet group/category actions: one bouquet select
     * scoped to the user's standard-target bouquets. No inline create - a bulk
     * selection's playlist is unknown until the action runs, so a quick-created
     * bouquet could not be targeted; the action validates the match instead.
     *
     * @return array<int, Field>
     */
    public static function getAddToBouquetSchema(): array
    {
        return [
            Select::make('bouquet')
                ->label(__('Bouquet'))
                ->required()
                ->searchable()
                ->options(fn (): array => Bouquet::query()
                    ->where('user_id', auth()->id())
                    ->whereNotNull('playlist_id')
                    ->with('playlist')
                    ->orderBy('name')
                    ->get()
                    ->mapWithKeys(fn (Bouquet $bouquet): array => [
                        $bouquet->id => $bouquet->name.' ('.($bouquet->playlist?->name ?? 'N/A').')',
                    ])
                    ->all())
                ->helperText(__('Bouquets are scoped to a single playlist; the selected groups must belong to it. Create bouquets under Playlist Bouquets.')),
        ];
    }

    /**
     * Merge the selected Group/Category records' stable names (name_internal) into a
     * bouquet's selections. Public static so tests can exercise the handler
     * directly. $type: 'live' | 'vod' | 'category'.
     */
    public static function addGroupRecordsToBouquet(SupportCollection $records, int $bouquetId, string $type): void
    {
        $bouquet = Bouquet::where('user_id', auth()->id())->find($bouquetId);
        if (! $bouquet || ! $bouquet->playlist_id) {
            Notification::make()->danger()->title(__('Bouquet not found'))->send();

            return;
        }

        $playlistIds = $records->pluck('playlist_id')->unique();
        if ($playlistIds->count() !== 1 || (int) $playlistIds->first() !== $bouquet->playlist_id) {
            Notification::make()
                ->danger()
                ->title(__('Playlist mismatch'))
                ->body(__('Bouquets are scoped to a single playlist. Select groups from the bouquet\'s own playlist only.'))
                ->send();

            return;
        }

        $key = match ($type) {
            'vod' => 'selected_vod_groups',
            'category' => 'selected_categories',
            default => 'selected_groups',
        };

        $names = $records
            ->map(fn ($record) => $record->name_internal ?? $record->name)
            ->filter()
            ->unique()
            ->values();

        $selections = $bouquet->group_selections ?? [];
        $current = $selections[$key] ?? [];
        $updated = array_values(array_unique(array_merge($current, $names->all())));
        $added = count($updated) - count($current);
        $selections[$key] = $updated;
        $bouquet->update(['group_selections' => $selections]);

        $body = __(':added added, :existing already present.', [
            'added' => $added,
            'existing' => $names->count() - $added,
        ]);

        Notification::make()
            ->success()
            ->title(__('Added to bouquet'))
            ->body($body)
            ->send();
    }

    public static function getAddGroupsToBouquetBulkAction(string $name = 'add_to_bouquet', string $type = 'live'): BulkAction
    {
        return BulkAction::make($name)
            ->label(__('Add to Bouquet'))
            ->schema(self::getAddToBouquetSchema())
            ->action(fn (Collection $records, array $data) => self::addGroupRecordsToBouquet($records, (int) $data['bouquet'], $type))
            ->deselectRecordsAfterCompletion()
            ->requiresConfirmation()
            ->icon('heroicon-o-rectangle-stack')
            ->modalIcon('heroicon-o-rectangle-stack')
            ->modalDescription(__('Add the selected group(s) to the chosen bouquet.'))
            ->modalSubmitActionLabel(__('Add now'));
    }

    public static function getAddGroupsToBouquetAction(string $name = 'add_to_bouquet', string $type = 'live'): Action
    {
        return Action::make($name)
            ->label(__('Add to Bouquet'))
            ->schema(self::getAddToBouquetSchema())
            ->action(fn ($record, array $data) => self::addGroupRecordsToBouquet(collect([$record]), (int) $data['bouquet'], $type))
            ->requiresConfirmation()
            ->icon('heroicon-o-rectangle-stack')
            ->modalIcon('heroicon-o-rectangle-stack')
            ->modalDescription(__('Add this group to the chosen bouquet.'))
            ->modalSubmitActionLabel(__('Add now'));
    }
}
