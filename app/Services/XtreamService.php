<?php

namespace App\Services;

use App\Exceptions\XtreamRateLimitedException;
use App\Models\Playlist;
use Carbon\CarbonImmutable;
use Exception;
use Illuminate\Support\Facades\Cache;
use Illuminate\Support\Facades\Http;
use Illuminate\Support\Facades\Log;
use Illuminate\Support\Str;

/**
 * Service to interact with Xtream Codes API for IPTV services.
 */
class XtreamService
{
    /**
     * How long to pause an account after it receives an HTTP 429.
     */
    protected const RATE_LIMIT_COOLDOWN_SECONDS = 900;

    /**
     * User agent sent when neither the caller nor the playlist provides one.
     */
    public const DEFAULT_USER_AGENT = 'VLC/3.0.21 LibVLC/3.0.21';

    protected string $server;

    protected string $user;

    protected string $pass;

    protected int $retryLimit;

    protected ?Playlist $playlist;

    protected ?array $xtream_config;

    protected ?string $userAgent = null;

    protected ?bool $disableSslVerification = null;

    /**
     * @var string[] Alternative server URLs for failover.
     */
    protected array $fallbackUrls = [];

    /**
     * Factory method to create an instance of XtreamService.
     *
     * @param  int  $retryLimit  Number of retries for HTTP requests
     */
    public static function make(
        ?Playlist $playlist = null,
        ?array $xtream_config = null,
        $retryLimit = 5
    ): self {
        $instance = new self;

        return $instance->init($playlist, $xtream_config, $retryLimit);
    }

    /**
     * Initialize the XtreamService with a Playlist or Xtream config.
     *
     * @param  int  $retryLimit  Number of retries for HTTP requests
     * @return bool|self Returns false if initialization fails, otherwise returns the instance.
     */
    public function init(
        ?Playlist $playlist = null,
        ?array $xtream_config = null,
        $retryLimit = 5
    ): bool|self {
        // If Playlist, and not an xtream playlist, return false
        if ($playlist && ! $playlist->xtream) {
            return false;
        }

        // Set Playlist and Xtream config
        $this->playlist = $playlist;
        $this->xtream_config = $xtream_config;

        // Setup server, user, and pass
        // Prefer Xtream config if provided directly
        if ($xtream_config) {
            $this->server = $xtream_config['url'] ?? '';
            $this->user = $xtream_config['username'] ?? '';
            $this->pass = $xtream_config['password'] ?? '';
        } elseif ($playlist) {
            $config = $playlist->xtream_config;
            $this->server = $config['url'] ?? '';
            $this->user = $config['username'] ?? '';
            $this->pass = $config['password'] ?? '';
        } else {
            return false;
        }

        $this->retryLimit = $retryLimit;

        // Load fallback URLs from playlist if available
        if ($playlist) {
            $allUrls = $playlist->getOrderedXtreamUrls();
            // Remove the primary URL (already set as $this->server)
            $primary = rtrim($this->server, '/');
            $this->fallbackUrls = array_values(array_filter(
                $allUrls,
                fn (string $u) => rtrim($u, '/') !== $primary
            ));
        }

        return $this;
    }

    /**
     * Set the request settings explicitly, for callers that only have raw
     * credentials (unsaved forms, aliases) and must not pass a playlist, since
     * that would also enable its URL failover. Null or empty values fall back
     * to the playlist, then to the defaults.
     */
    public function withRequestSettings(?string $userAgent, ?bool $disableSslVerification = null): self
    {
        $this->userAgent = $userAgent;
        $this->disableSslVerification = $disableSslVerification;

        return $this;
    }

    protected function call(string $url, int $timeout = 60 * 15)
    {
        if (! ($this->playlist || $this->xtream_config)) {
            throw new Exception('Config not initialized. Call init() first with Playlist or Xtream config array.');
        }

        // The limit is per account, and fallback URLs share the account's
        // credentials, so check once here rather than per host below.
        if ($retryAt = $this->activeRateLimitCooldownUntil()) {
            throw new XtreamRateLimitedException($retryAt);
        }

        $user_agent = $this->userAgent ?: $this->playlist?->user_agent ?: self::DEFAULT_USER_AGENT;
        $verify = ! ($this->disableSslVerification ?? $this->playlist?->disable_ssl_verification ?? false);

        // Try the primary URL first
        $result = $this->attemptCall($url, $timeout, $user_agent, $verify);
        if ($result !== null) {
            return $result;
        }

        // Primary failed — try fallback URLs
        if (! empty($this->fallbackUrls)) {
            $originalServer = $this->server;

            foreach ($this->fallbackUrls as $fallbackUrl) {
                // Normalize for use as a base URL in HTTP calls (no trailing slash, spaces encoded)
                $fallbackUrl = rtrim($fallbackUrl, '/');
                $fallbackCallUrl = str_replace(
                    rtrim($originalServer, '/'),
                    str($fallbackUrl)->replace(' ', '%20')->toString(),
                    $url
                );

                Log::info("Xtream failover: trying fallback URL {$fallbackUrl}", [
                    'playlist_id' => $this->playlist?->id,
                    'original_server' => $originalServer,
                ]);

                $result = $this->attemptCall($fallbackCallUrl, $timeout, $user_agent, $verify);
                if ($result !== null) {
                    // Failover succeeded — update the primary URL.
                    // Pass the raw (unencoded) URL so promoteXtreamUrl can match it
                    // against getOrderedXtreamUrls() which also returns raw URLs.
                    $this->server = $fallbackUrl;
                    if ($this->playlist) {
                        $this->playlist->promoteXtreamUrl($fallbackUrl);
                        Log::info("Xtream failover: rotated primary URL to {$fallbackUrl}", [
                            'playlist_id' => $this->playlist->id,
                        ]);
                    }

                    // Rebuild fallback list without the new primary
                    $this->fallbackUrls = array_values(array_filter(
                        $this->fallbackUrls,
                        fn (string $u) => rtrim($u, '/') !== rtrim($fallbackUrl, '/')
                    ));
                    if ($originalServer) {
                        $this->fallbackUrls[] = $originalServer;
                    }

                    return $result;
                }
            }
        }

        // All URLs exhausted — throw
        throw new Exception('All Xtream API URLs failed (primary + '.count($this->fallbackUrls).' fallbacks)');
    }

    /**
     * Attempt to call a URL with retries.
     *
     * @return array|null Response JSON on success, null on failure.
     */
    protected function attemptCall(string $url, int $timeout, string $userAgent, bool $verify): ?array
    {
        $attempts = 0;
        $response = null;

        do {
            try {
                $response = Http::timeout($timeout)
                    ->withOptions(['verify' => $verify])
                    ->withHeaders(['User-Agent' => $userAgent])
                    ->get($url);

                if ($response->ok()) {
                    return $response->json();
                }

                if ($response->status() === 429) {
                    // Account-wide limit: stop immediately instead of burning
                    // through the retry budget on a host that just refused us.
                    throw new XtreamRateLimitedException($this->beginRateLimitCooldown());
                }
            } catch (XtreamRateLimitedException $e) {
                throw $e;
            } catch (Exception $e) {
                // Connection error — continue retrying
            }

            $attempts++;
            if ($attempts < $this->retryLimit) {
                sleep(1);
            }
        } while ($attempts < $this->retryLimit);

        return null;
    }

    /**
     * Cache key for the rate-limit cooldown, scoped to the account
     * (username + password) rather than the host — fallback URLs share the
     * same credentials as the primary, so a 429 on any of them means the
     * whole account is limited, not just that one host.
     */
    /**
     * The resolved connection, for the Rust worker's provider requests (`vod_metadata::Xtream`).
     *
     * @return array{server: string, username: string, password: string, fallback_urls: array<int, string>, user_agent: string, verify_tls: bool, retry_limit: int}
     */
    public function rustConnection(): array
    {
        return [
            'server' => $this->server,
            'username' => $this->user,
            'password' => $this->pass,
            'fallback_urls' => array_values($this->fallbackUrls),
            'user_agent' => $this->userAgent ?: ($this->playlist !== null ? $this->playlist->user_agent : null) ?: self::DEFAULT_USER_AGENT,
            'verify_tls' => ! ($this->disableSslVerification ?? ($this->playlist !== null ? $this->playlist->disable_ssl_verification : null) ?? false),
            'retry_limit' => (int) $this->retryLimit,
        ];
    }

    /**
     * Whether the account is in a rate-limit cooldown (calls would throw XtreamRateLimitedException).
     */
    public function isRateLimited(): bool
    {
        return $this->activeRateLimitCooldownUntil() !== null;
    }

    /**
     * Start the account's cooldown after the Rust worker got a 429, as a PHP call would.
     */
    public function startRateLimitCooldown(): void
    {
        $this->beginRateLimitCooldown();
    }

    protected function rateLimitCacheKey(): string
    {
        return 'xtream-rate-limit:'.hash('sha256', mb_strtolower(trim($this->user)).'|'.$this->pass);
    }

    /**
     * The time a rate-limited account may be called again, or null if it's
     * not currently under cooldown.
     */
    protected function activeRateLimitCooldownUntil(): ?CarbonImmutable
    {
        $retryAt = Cache::get($this->rateLimitCacheKey());

        return $retryAt && $retryAt->isFuture() ? $retryAt : null;
    }

    /**
     * Start (or extend) the cooldown for this account after a 429.
     */
    protected function beginRateLimitCooldown(): CarbonImmutable
    {
        $retryAt = now()->addSeconds(self::RATE_LIMIT_COOLDOWN_SECONDS)->toImmutable();
        Cache::put($this->rateLimitCacheKey(), $retryAt, $retryAt);

        return $retryAt;
    }

    protected function makeUrl(string $action, array $extra = []): string
    {
        $params = array_merge([
            'username' => $this->user,
            'password' => $this->pass,
            'action' => $action,
        ], $extra);

        if (! Str::startsWith($this->server, 'http://') && ! Str::startsWith($this->server, 'https://')) {
            $this->server = 'http://'.$this->server; // ensure server URL starts with http:// or https://
        }

        return $this->server
            .'/player_api.php?'.http_build_query($params);
    }

    public function authenticate(): array
    {
        $url = $this->server
            ."/player_api.php?username={$this->user}&password={$this->pass}";

        return $this->call(url: $url, timeout: 5)['user_info'] ?? []; // set short timeout
    }

    public function userInfo($timeout = 5): array
    {
        $url = $this->server
            ."/player_api.php?username={$this->user}&password={$this->pass}";

        return $this->call(url: $url, timeout: $timeout) ?? []; // set short timeout
    }

    public function getLiveCategories(): array
    {
        return $this->call($this->makeUrl('get_live_categories')) ?? [];
    }

    public function getLiveStreams(?string $catId = null): array
    {
        $extra = $catId !== null ? ['category_id' => $catId] : [];

        return $this->call($this->makeUrl('get_live_streams', $extra)) ?? [];
    }

    public function getVodCategories(): array
    {
        return $this->call($this->makeUrl('get_vod_categories')) ?? [];
    }

    public function getVodStreams(string $catId): array
    {
        return $this->call($this->makeUrl('get_vod_streams', ['category_id' => $catId])) ?? [];
    }

    public function getSeriesCategories(): array
    {
        return $this->call($this->makeUrl('get_series_categories')) ?? [];
    }

    public function getSeries(string $catId): array
    {
        return $this->call($this->makeUrl('get_series', ['category_id' => $catId])) ?? [];
    }

    public function getVodInfo(string $vodId, int $timeout = 60): array
    {
        return $this->call($this->makeUrl('get_vod_info', ['vod_id' => $vodId]), $timeout) ?? [];
    }

    public function getSeriesInfo(string $seriesId, int $timeout = 60): array
    {
        return $this->call($this->makeUrl('get_series_info', ['series_id' => $seriesId]), $timeout) ?? [];
    }

    public function buildMovieUrl(string $id, ?string $ext): string
    {
        $ext = $ext ? ".{$ext}" : '';

        return "{$this->server}/movie/{$this->user}/{$this->pass}/{$id}{$ext}";
    }

    public function buildSeriesUrl(string $id, ?string $ext): string
    {
        $ext = $ext ? ".{$ext}" : '';

        return "{$this->server}/series/{$this->user}/{$this->pass}/{$id}{$ext}";
    }
}
