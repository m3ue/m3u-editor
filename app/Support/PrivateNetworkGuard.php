<?php

namespace App\Support;

use App\Models\ArrIntegration;
use App\Models\MediaServerIntegration;
use App\Models\User;
use App\Services\PlaylistService;
use App\Settings\GeneralSettings;
use Closure;
use CurlHandle;
use GuzzleHttp\Psr7\UriResolver;
use GuzzleHttp\Psr7\Utils;
use Illuminate\Http\Client\PendingRequest;
use Illuminate\Http\Client\Response;
use Illuminate\Support\Facades\Log;
use InvalidArgumentException;
use Psr\Http\Message\RequestInterface;
use Psr\Http\Message\ResponseInterface;
use Psr\Http\Message\UriInterface;
use RuntimeException;

/**
 * Centralised guard for outbound HTTP destinations. Used wherever the
 * app fetches an arbitrary operator-controlled URL - cache downloads,
 * webhook callbacks, logo proxies, managed-setup calls.
 *
 * Rules:
 *  - Scheme MUST be http or https.
 *  - Host MUST resolve to a non-private, non-reserved, non-loopback,
 *    non-link-local IP. This blocks SSRF to internal services
 *    (localhost admin panels, link-local metadata endpoints, RFC1918
 *    internal subnets).
 *  - Every redirect hop is held to the same rules - checking only the
 *    first URL lets a public host 302 the request onto 127.0.0.1.
 *  - Optional allow_private toggle for trusted deployments (test env,
 *    isolated lab setups) - opt-in only, never the default.
 *
 * Usage:
 *   PrivateNetworkGuard::assertUrlSafe($url);
 *   // throws on disallowed scheme or destination; returns true on safe.
 *
 *   PrivateNetworkGuard::get($url, fn () => Http::timeout(10));
 *   // GET with every hop checked and IP-pinned.
 */
class PrivateNetworkGuard
{
    /**
     * Exception code assertUrlSafe() uses when the host does not resolve,
     * so callers can tell "unreachable" apart from "refused".
     */
    public const UNRESOLVABLE_HOST = 1;

    /**
     * Determine whether an IP address is private, loopback, link-local,
     * multicast, or otherwise reserved.
     *
     * PHP's `FILTER_FLAG_NO_PRIV_RANGE | FILTER_FLAG_NO_RES_RANGE`
     * already covers RFC1918, loopback, link-local, the IPv6 ULA / link-
     * local blocks, and the reserved IPv4 ranges. It does NOT cover the
     * multicast blocks - those are checked explicitly below.
     *
     * CGNAT (100.64.0.0/10, RFC 6598) is intentionally NOT treated as
     * private here: operators routinely reach providers that live behind
     * ISP-side CGNAT (and Tailscale exit nodes commonly sit in that
     * range), and a false-positive rejection would block legitimate
     * downloads with no real SSRF-protection benefit. If a future threat
     * model requires CGNAT rejection, gate it behind an explicit
     * `$denyCgnat` parameter rather than changing this default.
     *
     * Multicast blocks ARE treated as unsafe: SSRF attempts can pivot to
     * multicast listeners on co-located infrastructure, and there is no
     * legitimate "operator reaches us at a multicast IP" use case here.
     *  - IPv4: 224.0.0.0/4 (first byte 0xE0-0xEF)
     *  - IPv6: ff00::/8 (first byte 0xFF)
     */
    public static function ipIsPrivate(string $ip): bool
    {
        if (! filter_var($ip, FILTER_VALIDATE_IP, FILTER_FLAG_NO_PRIV_RANGE | FILTER_FLAG_NO_RES_RANGE)) {
            return true;
        }

        $packed = @inet_pton($ip);
        if ($packed === false) {
            // Unparseable (and yet FILTER_VALIDATE_IP said it was fine) -
            // fail closed.
            return true;
        }

        if (strlen($packed) === 4) {
            // IPv4 multicast 224.0.0.0/4.
            $first = ord($packed[0]);
            if ($first >= 0xE0 && $first <= 0xEF) {
                return true;
            }
        } else {
            // IPv6 multicast ff00::/8.
            if (ord($packed[0]) === 0xFF) {
                return true;
            }
        }

        return false;
    }

    /**
     * Validate a URL for outbound HTTP use. Throws InvalidArgumentException
     * when the scheme is not http(s) or the host resolves to a
     * private/reserved address.
     *
     * `@` and other hostname tricks (numeric IPv4 in URL form, IPv6 with
     * zone, etc.) are rejected by parse_url + gethostbyname. Returns the
     * resolved IP as a string so callers can log the destination.
     */
    public static function assertUrlSafe(string $url, bool $allowPrivate = false): string
    {
        $parts = parse_url($url);
        if ($parts === false || empty($parts['scheme']) || empty($parts['host'])) {
            throw new InvalidArgumentException("URL is missing scheme or host: {$url}");
        }

        $scheme = strtolower($parts['scheme']);
        if ($scheme !== 'http' && $scheme !== 'https') {
            throw new InvalidArgumentException("URL scheme '{$scheme}' is not allowed (only http and https).");
        }

        $host = (string) $parts['host'];

        // Strip IPv6 brackets if present.
        $bareHost = trim($host, '[]');

        // If the host is a literal IP, validate it directly without DNS.
        if (filter_var($bareHost, FILTER_VALIDATE_IP) !== false) {
            if (! $allowPrivate && self::ipIsPrivate($bareHost)) {
                throw new InvalidArgumentException("URL host {$host} resolves to a private/reserved IP.");
            }

            return $bareHost;
        }

        // Hostname - resolve to its IP and validate.
        $ip = gethostbyname($bareHost);
        if ($ip === $bareHost) {
            // gethostbyname failed (returned the hostname back unchanged).
            throw new InvalidArgumentException("Could not resolve URL host: {$host}", self::UNRESOLVABLE_HOST);
        }

        if (! $allowPrivate && self::ipIsPrivate($ip)) {
            throw new InvalidArgumentException("URL host {$host} resolves to a private/reserved IP ({$ip}).");
        }

        return $ip;
    }

    /**
     * GET a URL with the HTTP client's own redirect-following disabled,
     * walking each Location manually so every hop passes assertUrlSafe()
     * and connects to the exact IP that was checked (CURLOPT_RESOLVE).
     * Pinning closes the DNS rebinding gap between the check and the
     * connect.
     *
     * @param  Closure(): PendingRequest  $makeRequest  Builds the base request (headers, timeout, stream mode) for each hop.
     *
     * @throws InvalidArgumentException When any hop is not a safe http(s) destination.
     * @throws RuntimeException When the chain is longer than $maxRedirects.
     */
    public static function get(string $url, Closure $makeRequest, int $maxRedirects = 5): Response
    {
        $current = $url;

        for ($i = 0; $i <= $maxRedirects; $i++) {
            $resolvedIp = self::assertUrlSafe($current);
            $parts = parse_url($current);
            $host = (string) $parts['host'];
            $port = (int) ($parts['port'] ?? (strtolower((string) $parts['scheme']) === 'https' ? 443 : 80));

            $response = $makeRequest()
                ->withOptions([
                    'allow_redirects' => false,
                    'curl' => [
                        CURLOPT_RESOLVE => [trim($host, '[]').":{$port}:{$resolvedIp}"],
                    ],
                ])
                ->get($current);

            $location = $response->header('Location');
            if (! $response->redirect() || ! $location) {
                return $response;
            }

            $current = (string) UriResolver::resolve(Utils::uriFor($current), Utils::uriFor($location));
        }

        throw new RuntimeException("Exceeded {$maxRedirects} redirects while fetching {$url}.");
    }

    /**
     * Guzzle options for requests get() can't make (POST, custom bodies).
     * They keep the HTTP client's own redirect handling (POST downgraded
     * to GET on 302/303, Authorization dropped on cross-origin hops) but:
     *  - refuse to follow a hop to a non-http(s) or private destination
     *    (fails fast with a readable error), and
     *  - check the IP cURL actually connected to, on every hop, before
     *    the request is sent (CURLOPT_PREREQFUNCTION). This is what
     *    closes DNS rebinding and dual-stack tricks (public A record,
     *    loopback AAAA record): a hostname check alone resolves the name
     *    separately from the connect.
     *
     * @return array{allow_redirects: array{on_redirect: Closure}, curl: array<int, Closure>}
     */
    public static function connectGuardOptions(): array
    {
        return [
            'allow_redirects' => [
                'on_redirect' => static function (RequestInterface $request, ResponseInterface $response, UriInterface $uri): void {
                    self::assertUrlSafe((string) $uri);
                },
            ],
            'curl' => [
                CURLOPT_PREREQFUNCTION => self::connectedPeerGuard(...),
            ],
        ];
    }

    /**
     * CURLOPT_PREREQFUNCTION callback: runs after the connection is made
     * and before the request is sent. Aborts (cURL error 42) when the
     * connected peer is a private/reserved address.
     */
    public static function connectedPeerGuard(CurlHandle $handle, string $primaryIp, string $localIp, int $primaryPort, int $localPort): int
    {
        if (! self::ipIsPrivate($primaryIp)) {
            return CURL_PREREQFUNC_OK;
        }

        Log::warning('PrivateNetworkGuard blocked a connection to a private/reserved address', [
            'ip' => $primaryIp,
            'port' => $primaryPort,
        ]);

        return CURL_PREREQFUNC_ABORT;
    }

    /**
     * Whether stream checks (availability, stability, ffprobe probes and
     * channel scrubbers) run for this user's channels may reach private or
     * reserved addresses. Admins' checks always can, for tuners on the local
     * network; everyone else's only when ALLOW_PRIVATE_STREAM_CHECKS or the
     * allow_private_addresses setting is on.
     */
    public static function allowsPrivateStreamChecks(User|int|null $user): bool
    {
        if (config('proxy.allow_private_stream_checks') || app(GeneralSettings::class)->allow_private_addresses) {
            return true;
        }

        if ($user instanceof User) {
            return $user->isAdmin();
        }

        if ($user === null) {
            return false;
        }

        return (bool) User::whereKey($user)->value('is_admin');
    }

    /**
     * Why a stream check of this URL is refused, or null when it may run.
     * Refused: non-http(s) schemes and hosts that are or resolve to a
     * private/reserved IP. A host that does not resolve is not refused, so
     * the check itself runs and reports the stream as offline.
     *
     * The message is deliberately generic: it must not echo the resolved IP
     * back to the user.
     */
    public static function streamCheckRefusal(string $url, bool $allowPrivate): ?string
    {
        if ($allowPrivate) {
            return null;
        }

        try {
            self::assertUrlSafe($url);
        } catch (InvalidArgumentException $e) {
            if ($e->getCode() === self::UNRESOLVABLE_HOST) {
                return null;
            }

            return 'Stream checks can only reach public http(s) addresses.';
        }

        return null;
    }

    /**
     * HTTP client options for a stream check: the connect guard (every
     * redirect hop and the connected IP held to the private-address rules)
     * unless private destinations are allowed.
     *
     * @return array<string, mixed>
     */
    public static function streamCheckOptions(bool $allowPrivate): array
    {
        return $allowPrivate ? [] : self::connectGuardOptions();
    }

    /**
     * Whether playlist, Xtream and EPG source requests for this owner may reach
     * private or reserved addresses. Admins' sources always can, for servers
     * on the local network; everyone else's only when
     * ALLOW_PRIVATE_SOURCE_URLS or, with that unset, the allow_private_sources
     * setting is on.
     */
    public static function allowsPrivateSources(?User $owner): bool
    {
        return self::everyoneMayUsePrivateSources() || $owner?->isAdmin();
    }

    private static function everyoneMayUsePrivateSources(): bool
    {
        return (bool) (config('proxy.allow_private_source_urls') ?? app(GeneralSettings::class)->allow_private_sources);
    }

    /**
     * HTTP client options for fetching a playlist, Xtream or EPG source. Unless
     * the owner may reach private addresses, the URL, every redirect hop and
     * the connected IP are held to the private-address rules: the response is
     * readable by the owner, so an internal one would leak (GHSA-qx63-c4gw-jr24).
     *
     * A host that does not resolve is left for the request itself to report.
     * The refusal message is stored on the source, so it must not echo the
     * resolved IP.
     *
     * @return array<string, mixed>
     *
     * @throws InvalidArgumentException When the URL is refused.
     */
    public static function sourceRequestOptions(string $url, ?User $owner): array
    {
        if (self::allowsPrivateSources($owner)) {
            return [];
        }

        return self::publicRequestOptions($url, 'This source points to a private network address or an unsupported URL. Only administrators can use private addresses, unless an admin allows them for everyone in Settings > General.');
    }

    /**
     * Whether this integration (Emby, Jellyfin, Plex, WebDAV, AIOStreams, Radarr
     * or Sonarr) may be on a private or reserved address. An admin's always can; everyone
     * else's only once an admin allows it in Settings > General, since it
     * lets the owner reach other services on the server's network.
     */
    public static function allowsPrivateServer(MediaServerIntegration|ArrIntegration $integration): bool
    {
        // An unsaved integration (a form's connection test) is the signed-in user's
        $owner = $integration->user_id ?? auth()->id();

        return ($owner !== null && User::whereKey($owner)->value('is_admin'))
            || app(GeneralSettings::class)->allow_private_addresses;
    }

    /**
     * HTTP client options for a request to an integration's server, held to the same
     * rules as sourceRequestOptions().
     *
     * @param  string|null  $url  The integration's own address when null.
     * @return array<string, mixed>
     *
     * @throws InvalidArgumentException When the URL is refused.
     */
    public static function serverRequestOptions(MediaServerIntegration|ArrIntegration $integration, ?string $url = null): array
    {
        if (self::allowsPrivateServer($integration)) {
            return [];
        }

        $url ??= $integration instanceof MediaServerIntegration && $integration->type === 'aiostreams'
            ? (string) $integration->manifest_url
            : $integration->base_url;

        return self::publicRequestOptions($url, self::privateAddressRefusal());
    }

    /**
     * serverRequestOptions() for a tuner a Plex server's owner registered:
     * usually this editor's own, so one on the editor's address is reached too.
     * It isn't followed from there, as a stream's link redirects wherever its
     * channel points.
     *
     * @return array<string, mixed>
     *
     * @throws InvalidArgumentException When the URL is refused.
     */
    public static function tunerRequestOptions(MediaServerIntegration $integration, string $url): array
    {
        if (! self::allowsPrivateServer($integration) && self::isOriginOf(self::ownOrigins(), $url)) {
            return ['allow_redirects' => false];
        }

        return self::serverRequestOptions($integration, $url);
    }

    /**
     * Whether a server's URL may be opened, by m3u-proxy or FFmpeg too.
     */
    public static function serverUrlAllowed(MediaServerIntegration|ArrIntegration $integration, string $url): bool
    {
        return self::streamCheckRefusal($url, self::allowsPrivateServer($integration)) === null;
    }

    /**
     * Set the rules of serverRequestOptions() on a raw cURL handle.
     *
     * @throws InvalidArgumentException When the URL is refused.
     */
    public static function guardServerHandle(CurlHandle $handle, MediaServerIntegration $integration, string $url): void
    {
        $options = self::serverRequestOptions($integration, $url);
        if ($options === []) {
            return;
        }

        curl_setopt_array($handle, $options['curl'] + [
            CURLOPT_PROTOCOLS_STR => 'http,https',
            CURLOPT_REDIR_PROTOCOLS_STR => 'http,https',
        ]);
    }

    /**
     * The origins a user's streams may reach on private addresses, all others
     * being refused: the editor's own, which serve its recordings and media.
     * Null is no limit, for a user whose stream checks or sources may reach
     * private addresses, as a tuner's playlist lists its streams on the local
     * network. The proxy takes the same list, to hold each redirect to.
     *
     * @return array<int, string>|null
     */
    public static function streamOrigins(?int $ownerId): ?array
    {
        if (self::everyoneMayUsePrivateSources() || self::allowsPrivateStreamChecks($ownerId)) {
            return null;
        }

        return self::ownOrigins();
    }

    /**
     * Where the editor itself answers: APP_URL, the Proxy URL Override its
     * network channels and tuners are written with, and DVR_STREAM_BASE_URL.
     *
     * @return array<int, string>
     */
    private static function ownOrigins(): array
    {
        // Not url(), which follows the request's Host header
        $app = rtrim((string) config('app.url'), '/');
        if (config('app.port') && parse_url($app, PHP_URL_PORT) === null && parse_url($app, PHP_URL_SCHEME) !== 'https') {
            $app .= ':'.config('app.port');
        }

        return array_values(array_unique(array_filter([$app, PlaylistService::getBaseUrl(), config('dvr.stream_base_url')])));
    }

    /**
     * Whether a URL may be streamed, held to its owner's streamOrigins().
     *
     * @param  array<int, string>|null  $origins
     */
    public static function streamSourceAllowed(string $url, ?array $origins): bool
    {
        return $origins === null
            || self::isOriginOf($origins, $url)
            || self::streamCheckRefusal($url, allowPrivate: false) === null;
    }

    public static function privateAddressRefusal(): string
    {
        return __('Only admins can use private addresses. An admin can allow them for everyone in Settings > General.');
    }

    /**
     * Whether two URLs share a scheme, host and port.
     */
    public static function sameOrigin(string $one, string $other): bool
    {
        return self::isOriginOf([$one], $other);
    }

    /**
     * @param  array<int, string>  $origins
     */
    private static function isOriginOf(array $origins, string $url): bool
    {
        return in_array(self::origin($url), array_filter(array_map(self::origin(...), $origins)), true);
    }

    private static function origin(string $url): ?string
    {
        $parts = parse_url($url);
        if (empty($parts['scheme']) || empty($parts['host'])) {
            return null;
        }

        $scheme = strtolower($parts['scheme']);

        return $scheme.'://'.strtolower($parts['host']).':'.($parts['port'] ?? ($scheme === 'https' ? 443 : 80));
    }

    /**
     * Options that hold the URL, every redirect hop and the connected IP to
     * public http(s) addresses.
     *
     * @return array{allow_redirects: array{on_redirect: Closure}, curl: array<int, Closure>}
     *
     * @throws InvalidArgumentException When the URL is refused.
     */
    private static function publicRequestOptions(string $url, string $refusal): array
    {
        $assertAllowed = static function (string $url) use ($refusal): void {
            if (self::streamCheckRefusal($url, allowPrivate: false) !== null) {
                throw new InvalidArgumentException($refusal);
            }
        };

        $assertAllowed($url);

        $options = self::connectGuardOptions();
        $options['allow_redirects']['on_redirect'] = static function (RequestInterface $request, ResponseInterface $response, UriInterface $uri) use ($assertAllowed): void {
            $assertAllowed((string) $uri);
        };

        return $options;
    }
}
