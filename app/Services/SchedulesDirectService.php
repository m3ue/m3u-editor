<?php

namespace App\Services;

use App\Exceptions\SchedulesDirectAuthBlockedException;
use App\Exceptions\SchedulesDirectRateLimitException;
use App\Exceptions\SchedulesDirectServerException;
use App\Exceptions\SchedulesDirectTokenExpiredException;
use App\Models\Epg;
use Carbon\Carbon;
use Closure;
use Exception;
use Illuminate\Contracts\Cache\LockTimeoutException;
use Illuminate\Http\Client\ConnectionException;
use Illuminate\Http\Client\RequestException;
use Illuminate\Http\Client\Response;
use Illuminate\Support\Facades\Cache;
use Illuminate\Support\Facades\Http;
use Illuminate\Support\Facades\Log;
use Throwable;

/**
 * Service to interact with the SchedulesDirect API for EPG data.
 */
class SchedulesDirectService
{
    private const API_VERSION = '20141201';

    private const BASE_URL = 'https://json.schedulesdirect.org';

    private static string $USER_AGENT = 'm3u-editor/dev';

    /**
     * Error code indicating the user's account is not enabled for debug routing.
     * When received, we must disable debug mode to prevent the user from being blocked.
     */
    private const DEBUG_NOT_ENABLED_CODE = 2055;

    private const LINEUP_ALREADY_IN_ACCOUNT_CODE = 2101;

    private const MAX_LINEUPS_CODE = 2102;

    private const LINEUP_NOT_IN_ACCOUNT_CODE = 2104;

    private const TOO_MANY_LINEUP_CHANGES_CODE = 2107;

    /** No token was sent with the request. */
    public const NO_TOKEN_CODE = 1004;

    // /image codes. Schedules Direct reuses the account and token codes on
    // /image (4001 account expired, 4006 token expired, 1004 no token), but these
    // are its own.

    /** Image not found (HTTP 404); the URI must not be requested again. */
    public const IMAGE_NOT_FOUND_CODE = 5000;

    /** Subscriber daily image download limit reached (HTTP 200 with a JSON body). */
    public const EXCEED_DOWNLOAD_LIMIT_CODE = 5002;

    /** Trial account daily image download limit reached (HTTP 200 with a JSON body). */
    public const EXCEED_DOWNLOAD_LIMIT_TRIAL_CODE = 5003;

    /** Over 1,000 not-found image requests in a day; the address is blocked for 1 day (HTTP 403). */
    public const IMAGE_ADDRESS_BLOCKED_CODE = 5004;

    /** Token has expired; the stored token must be discarded and re-requested once. */
    public const TOKEN_EXPIRED_CODE = 4006;

    /** Exceeded the maximum number of logins in 24 hours. */
    public const TOO_MANY_LOGINS_CODE = 4009;

    /** Too many distinct IP addresses used the account in 24 hours. */
    public const TOO_MANY_UNIQUE_IPS_CODE = 4010;

    // /token rejections that retrying can never fix. Only ACCOUNT_EXPIRED is
    // also returned by /image; the rest are only interpreted on a /token response.
    public const ACCOUNT_EXPIRED_CODE = 4001;

    public const INVALID_HASH_CODE = 4002;

    public const INVALID_USER_CODE = 4003;

    public const JSON_ACCESS_DISABLED_CODE = 4005;

    public const APPLICATION_DISABLED_CODE = 4007;

    public const ACCOUNT_INACTIVE_CODE = 4008;

    private const PERMANENT_LOGIN_ERRORS = [
        self::ACCOUNT_EXPIRED_CODE => 'ACCOUNT_EXPIRED',
        self::INVALID_HASH_CODE => 'INVALID_HASH',
        self::INVALID_USER_CODE => 'INVALID_USER',
        self::JSON_ACCESS_DISABLED_CODE => 'JSON_ACCOUNT_ACCESS_DISABLED',
        self::APPLICATION_DISABLED_CODE => 'APPLICATION_DISABLED',
        self::ACCOUNT_INACTIVE_CODE => 'ACCOUNT_INACTIVE',
    ];

    /**
     * Permanent rejections of one EPG's credentials rather than of the account,
     * so they only block the rows that send the same username and password.
     */
    private const CREDENTIAL_LOGIN_ERRORS = [self::INVALID_HASH_CODE, self::INVALID_USER_CODE];

    /** Too many failed logins; Schedules Direct locks the account for 15 minutes. */
    public const ACCOUNT_LOCKOUT_CODE = 4004;

    private const ACCOUNT_LOCKOUT_MINUTES = 15;

    /**
     * Length of the cooldown after a 4009/4010 rejection. Schedules Direct counts
     * its login limits over a rolling 24 hours from the first request.
     */
    private const LOGIN_LIMIT_COOLDOWN_HOURS = 24;

    /** Upper bound, in minutes, of the exponential backoff after a server error. */
    private const BACKOFF_MAX_MINUTES = 60;

    /**
     * Safety margin subtracted from the provider's real token expiry when persisting
     * it, so a request never goes out with a token that expires in flight.
     */
    private const TOKEN_EXPIRY_SKEW_SECONDS = 60;

    /**
     * Hard cap on a single /token HTTP call. A hung authentication must not pin
     * the per-account lock for its full TTL or stall the worker.
     */
    private const TOKEN_HTTP_TIMEOUT_SECONDS = 45;

    /** How long a single-flight authentication holds the per-account lock. */
    private const AUTH_LOCK_SECONDS = 30;

    /** How long a waiting worker blocks for the in-flight authentication to finish. */
    private const AUTH_LOCK_WAIT_SECONDS = 25;

    /**
     * The current EPG model being used for requests (used to check/update sd_debug)
     */
    private ?Epg $currentEpg = null;

    private const SCHEDULES_TIMEOUT = 240;

    private const DEFAULT_TIMEOUT = 60;              // Default timeout

    public function __construct()
    {
        // Set a more descriptive user agent
        self::$USER_AGENT = 'm3u-editor/'.config('dev.version');
    }

    /**
     * Build HTTP headers for SchedulesDirect API requests.
     * Includes RouteTo:debug header when sd_debug is enabled on the current EPG.
     */
    private function buildHeaders(?string $token = null): array
    {
        $headers = [
            'User-Agent' => self::$USER_AGENT,
        ];

        if ($token) {
            $headers['token'] = $token;
        }

        // Add debug routing header if sd_debug is enabled
        if ($this->currentEpg && $this->currentEpg->sd_debug) {
            $headers['RouteTo'] = 'debug';
            Log::debug('Adding RouteTo:debug header for SchedulesDirect request');
        }

        return $headers;
    }

    /**
     * Handle error code 2055 (debug not enabled) by disabling sd_debug on the EPG.
     * This prevents the user from being blocked if their account isn't enabled for debugging.
     */
    private function handleDebugNotEnabledError(): void
    {
        if ($this->currentEpg && $this->currentEpg->sd_debug) {
            Log::warning('SchedulesDirect returned code 2055 - disabling sd_debug to prevent user from being blocked', [
                'epg_id' => $this->currentEpg->id,
            ]);

            $this->currentEpg->update(['sd_debug' => false]);
            $this->currentEpg->refresh();
        }
    }

    /**
     * Set the current EPG model for tracking debug state
     */
    public function setCurrentEpg(?Epg $epg): self
    {
        $this->currentEpg = $epg;

        return $this;
    }

    /**
     * Resolve the canonical token expiry from a /token response.
     *
     * Schedules Direct returns `tokenExpires` as the UNIX epoch at which the
     * token stops working. `datetime` / `serverTime` are the server's current
     * clock and must never be treated as an expiry. When `serverTime` is
     * present the remaining lifetime is measured on SD's clock, so a local
     * clock that runs behind cannot keep using a token SD has already expired.
     * When `tokenExpires` is absent we fall back to the documented 24-hour
     * lifetime. A small skew margin is subtracted so a request never leaves
     * with a token that lapses in flight.
     *
     * @param  array<string, mixed>  $data
     */
    private function resolveTokenExpiry(array $data): Carbon
    {
        $tokenExpires = $data['tokenExpires'] ?? null;
        $serverTime = $data['serverTime'] ?? null;

        $expiresAt = match (true) {
            is_numeric($tokenExpires) && is_numeric($serverTime) => now()->addSeconds(max(0, (int) $tokenExpires - (int) $serverTime)),
            // Carbon 3 returns a UTC instance from a bare timestamp; pin it to the
            // app timezone so it round-trips through the tz-naive datetime column.
            is_numeric($tokenExpires) => Carbon::createFromTimestamp((int) $tokenExpires, config('app.timezone')),
            // Elapsed seconds, not a calendar day, which is 23 or 25 hours across DST.
            default => now()->addSeconds(86400),
        };

        return $expiresAt->subSeconds(self::TOKEN_EXPIRY_SKEW_SECONDS);
    }

    /**
     * POST credentials to /token, transparently retrying once without the debug
     * header if the account is not enabled for debug routing (code 2055).
     *
     * @return array<string, mixed> the decoded response body
     */
    private function postToken(string $username, string $passwordHash, bool $withEpgHeaders): array
    {
        $headers = $withEpgHeaders
            ? $this->buildHeaders()
            : ['User-Agent' => self::$USER_AGENT];

        $payload = ['username' => $username, 'password' => $passwordHash];

        $response = $this->sendTokenRequest($headers, $payload);
        $data = $response->json() ?? [];

        if (($data['code'] ?? null) === self::DEBUG_NOT_ENABLED_CODE) {
            $this->handleDebugNotEnabledError();

            Log::debug('Retrying authentication without debug header');
            $response = $this->sendTokenRequest(['User-Agent' => self::$USER_AGENT], $payload);
            $data = $response->json() ?? [];
        }

        if ($response->serverError()) {
            throw new SchedulesDirectServerException("SchedulesDirect authentication failed with HTTP {$response->status()}", $response->status());
        }

        // Maintenance (3000 SERVICE_OFFLINE) is temporary whatever HTTP status it
        // arrives with, so it is backed off rather than treated as a rejection.
        if ($this->isServiceOffline($data)) {
            throw new SchedulesDirectServerException('SchedulesDirect is offline for maintenance (code '.($data['code'] ?? 'SERVICE_OFFLINE').')', (int) ($data['code'] ?? 0));
        }

        // Schedules Direct returns its rejections (4001, 4009, ...) with an HTTP
        // 4xx and a `code` in the body, which callers inspect. A 4xx without a
        // code came from something in between (proxy, WAF), so it is backed off
        // like a server error.
        if ($response->failed() && ! isset($data['code'])) {
            throw new SchedulesDirectServerException("SchedulesDirect authentication failed with HTTP {$response->status()}", $response->status());
        }

        return $data;
    }

    /**
     * @param  array<string, string>  $headers
     * @param  array<string, string>  $payload
     *
     * @throws SchedulesDirectServerException when the request times out or cannot connect
     */
    private function sendTokenRequest(array $headers, array $payload): Response
    {
        try {
            return Http::withHeaders($headers)
                ->timeout(self::TOKEN_HTTP_TIMEOUT_SECONDS)
                ->post(self::BASE_URL.'/'.self::API_VERSION.'/token', $payload);
        } catch (ConnectionException $e) {
            throw new SchedulesDirectServerException("SchedulesDirect authentication request failed: {$e->getMessage()}", 0, $e);
        }
    }

    /**
     * Authenticate with SchedulesDirect using raw credentials (no EPG persistence).
     *
     * @return array{token: string, expires: int}
     */
    public function authenticate(string $username, string $password): array
    {
        // The form actions (lineup search, test connection) call this repeatedly,
        // so reuse a still-valid token for the same credentials instead of
        // logging in again each time.
        $cacheKey = 'sd-token:'.hash('sha256', mb_strtolower(trim($username)).'|'.hash('sha1', $password));
        $cached = Cache::get($cacheKey);
        if (is_array($cached) && ($cached['expires'] ?? 0) > now()->addSeconds(60)->getTimestamp()) {
            return $cached;
        }

        $data = $this->postToken($username, hash('sha1', $password), withEpgHeaders: false);

        if ($reason = $this->loginLimitReason($data)) {
            throw new SchedulesDirectRateLimitException($this->loginCooldownEndsAt($reason), reason: $reason);
        }

        if ($code = $this->permanentLoginErrorCode($data)) {
            throw new SchedulesDirectAuthBlockedException($this->permanentLoginErrorMessage($code, $data), $code);
        }

        if (isset($data['code']) && $data['code'] !== 0) {
            throw new Exception('Authentication error: '.($data['message'] ?? $data['response'] ?? 'Unknown error'));
        }

        $result = [
            'token' => $data['token'],
            'expires' => $this->resolveTokenExpiry($data)->getTimestamp(),
        ];

        Cache::put($cacheKey, $result, max(1, $result['expires'] - now()->getTimestamp()));

        return $result;
    }

    /**
     * Authenticate using an EPG model with stored credentials.
     *
     * Authentication is single-flight per Schedules Direct account: only one
     * worker may hold the per-account lock and issue a /token request at a time.
     * Workers that arrive while a peer is authenticating wait for the lock, then
     * reuse the token the peer stored instead of logging in again.
     *
     * Coordination is per provider account, not per EPG row: several EPGs may
     * share one Schedules Direct login, so a still-valid token is copied from a
     * sibling before requesting a new one, and a 4009 cooldown fences the whole
     * account.
     *
     * @return array{token: string, expires: int}
     *
     * @throws SchedulesDirectRateLimitException when a 4009 cooldown is active or freshly triggered
     */
    public function authenticateFromEpg(Epg $epg): array
    {
        if (! $epg->sd_username || ! $epg->sd_password) {
            throw new Exception('SchedulesDirect credentials not configured');
        }

        // Set the current EPG for debug header tracking
        $this->setCurrentEpg($epg);

        $this->assertLoginAllowed($epg);

        // Namespacing hash only, not a security boundary: keeps the lock key
        // stable and free of characters the cache store might choke on. Folded
        // to lowercase so rows that differ only by username casing still share
        // the lock.
        $lock = Cache::lock(
            'sd-auth:'.hash('sha256', mb_strtolower(trim((string) $epg->sd_username))),
            self::AUTH_LOCK_SECONDS,
        );

        try {
            $lock->block(self::AUTH_LOCK_WAIT_SECONDS);
        } catch (LockTimeoutException) {
            // A peer is authenticating and is taking longer than our patience.
            // Reuse whatever it (or a sibling EPG) has stored by now, otherwise
            // give up for this run.
            $epg->refresh();
            if ($epg->hasValidSchedulesDirectToken()) {
                return ['token' => $epg->sd_token, 'expires' => $epg->sd_token_expires_at->getTimestamp()];
            }
            if ($reused = $this->reuseSiblingSchedulesDirectToken($epg)) {
                return $reused;
            }
            $this->assertLoginAllowed($epg);
            throw new Exception('Timed out waiting for a concurrent SchedulesDirect authentication');
        }

        try {
            // Re-check under the lock: a peer may have just refreshed the token,
            // or recorded a rejection, cooldown or backoff while we were waiting.
            // Every failure below is recorded before the lock is released, so a
            // waiting worker never repeats a login that just failed.
            $epg->refresh();
            if ($epg->hasValidSchedulesDirectToken()) {
                return ['token' => $epg->sd_token, 'expires' => $epg->sd_token_expires_at->getTimestamp()];
            }
            if ($reused = $this->reuseSiblingSchedulesDirectToken($epg)) {
                return $reused;
            }
            $this->assertLoginAllowed($epg);

            try {
                $data = $this->postToken($epg->sd_username, hash('sha1', $epg->sd_password), withEpgHeaders: true);
            } catch (SchedulesDirectServerException $e) {
                throw new SchedulesDirectRateLimitException($this->beginBackoff($epg), $e->getMessage(), $e, SchedulesDirectRateLimitException::REASON_SERVER_ERROR);
            }

            if ($reason = $this->loginLimitReason($data)) {
                $retryAt = $this->beginLoginCooldown($epg, $reason);
                throw new SchedulesDirectRateLimitException($retryAt, reason: $reason);
            }

            if ($code = $this->permanentLoginErrorCode($data)) {
                $this->rejectLogin($epg, $code, $data);
            }

            if ((isset($data['code']) && $data['code'] !== 0) || empty($data['token'])) {
                // Malformed response (no token, or a non-numeric code): back off
                // exponentially rather than retrying on the fixed schedule.
                $message = 'SchedulesDirect login failed: '.($data['message'] ?? $data['response'] ?? 'Unknown error');
                throw new SchedulesDirectRateLimitException($this->beginBackoff($epg), $message, reason: SchedulesDirectRateLimitException::REASON_LOGIN_FAILED);
            }

            $expiresAt = $this->resolveTokenExpiry($data);

            $epg->update([
                'sd_token' => $data['token'],
                'sd_token_expires_at' => $expiresAt,
                // A successful login clears any prior rate-limit or backoff state.
                'sd_login_cooldown_until' => null,
                'sd_cooldown_reason' => null,
                'sd_backoff_attempts' => 0,
            ]);

            // The provider account is authenticating again, so lift the cooldown
            // from every sibling EPG that shares this login.
            $this->clearSiblingSchedulesDirectLoginCooldown($epg);

            return [
                'token' => $data['token'],
                'expires' => $expiresAt->getTimestamp(),
            ];
        } finally {
            $lock->release();
        }
    }

    /**
     * Copy a still-valid Schedules Direct token from another EPG that shares this
     * provider account onto $epg, so no /token request is needed. The provider
     * issues one token per account; sharing it avoids a redundant login.
     *
     * @return array{token: string, expires: int}|null
     */
    private function reuseSiblingSchedulesDirectToken(Epg $epg): ?array
    {
        if (! $epg->sd_username) {
            return null;
        }

        $sibling = Epg::query()
            ->schedulesDirectAccount((string) $epg->sd_username, $epg->user_id)
            ->whereKeyNot($epg->getKey())
            ->whereNotNull('sd_token')
            ->where('sd_token_expires_at', '>', now()->addSeconds(60))
            ->orderByDesc('sd_token_expires_at')
            ->first();

        if (! $sibling || ! $sibling->hasValidSchedulesDirectToken()) {
            return null;
        }

        $epg->update([
            'sd_token' => $sibling->sd_token,
            'sd_token_expires_at' => $sibling->sd_token_expires_at,
            'sd_login_cooldown_until' => null,
            'sd_cooldown_reason' => null,
        ]);

        Log::debug('SchedulesDirect token reused from a sibling EPG on the same account', [
            'epg_id' => $epg->id,
            'sibling_epg_id' => $sibling->id,
        ]);

        return [
            'token' => $sibling->sd_token,
            'expires' => $sibling->sd_token_expires_at->getTimestamp(),
        ];
    }

    /**
     * Clear the login-limit cooldown on every other EPG that shares this
     * provider account after a successful authentication.
     */
    private function clearSiblingSchedulesDirectLoginCooldown(Epg $epg): void
    {
        if (! $epg->sd_username) {
            return;
        }

        Epg::query()
            ->schedulesDirectAccount((string) $epg->sd_username, $epg->user_id)
            ->whereKeyNot($epg->getKey())
            ->where(fn ($query) => $query->whereNotNull('sd_login_cooldown_until')->orWhere('sd_backoff_attempts', '>', 0))
            ->update(['sd_login_cooldown_until' => null, 'sd_cooldown_reason' => null, 'sd_backoff_attempts' => 0]);
    }

    /**
     * Refuse to issue a /token request while the account has a recorded
     * permanent rejection, a login-limit cooldown or a server-error backoff.
     *
     * @throws SchedulesDirectAuthBlockedException
     * @throws SchedulesDirectRateLimitException
     */
    private function assertLoginAllowed(Epg $epg): void
    {
        if ($epg->isSchedulesDirectAuthBlocked()) {
            throw new SchedulesDirectAuthBlockedException(
                (string) ($epg->sd_auth_blocked_message ?: 'SchedulesDirect rejected the login for this account.'),
                (int) $epg->sd_auth_blocked_code,
            );
        }

        if ($retryAt = $epg->activeSchedulesDirectAccountCooldownUntil()) {
            throw new SchedulesDirectRateLimitException($retryAt, reason: $this->activeCooldownReason($epg));
        }
    }

    /**
     * Why the account's latest-ending cooldown was entered. Cooldowns recorded
     * before the reason was stored were all login-limit (4009) cooldowns.
     */
    private function activeCooldownReason(Epg $epg): string
    {
        $reason = $epg->sd_username
            ? Epg::query()
                ->schedulesDirectAccount((string) $epg->sd_username, $epg->user_id)
                ->where('sd_login_cooldown_until', '>', now())
                ->orderByDesc('sd_login_cooldown_until')
                ->value('sd_cooldown_reason')
            : $epg->sd_cooldown_reason;

        return $reason ?? SchedulesDirectRateLimitException::REASON_TOO_MANY_LOGINS;
    }

    /**
     * True for Schedules Direct's maintenance response (3000 SERVICE_OFFLINE, or
     * any other 3xxx service code).
     *
     * @param  array<string, mixed>  $data
     */
    private function isServiceOffline(array $data): bool
    {
        $code = $data['code'] ?? null;

        return ($data['response'] ?? null) === 'SERVICE_OFFLINE'
            || (is_numeric($code) && (int) $code >= 3000 && (int) $code < 4000);
    }

    /**
     * The rate-limit reason for a 4004/4009/4010 /token rejection, or null.
     *
     * @param  array<string, mixed>  $data
     */
    private function loginLimitReason(array $data): ?string
    {
        $code = $data['code'] ?? null;
        $response = $data['response'] ?? null;

        return match (true) {
            $code === self::TOO_MANY_LOGINS_CODE || $response === 'TOO_MANY_LOGINS' => SchedulesDirectRateLimitException::REASON_TOO_MANY_LOGINS,
            $code === self::TOO_MANY_UNIQUE_IPS_CODE || $response === 'TOO_MANY_UNIQUE_IPS' => SchedulesDirectRateLimitException::REASON_TOO_MANY_UNIQUE_IPS,
            $code === self::ACCOUNT_LOCKOUT_CODE || $response === 'ACCOUNT_LOCKOUT' => SchedulesDirectRateLimitException::REASON_ACCOUNT_LOCKOUT,
            default => null,
        };
    }

    /**
     * The code of a /token rejection that must not be retried automatically, or
     * null. Besides the known permanent codes this includes any other error code
     * Schedules Direct returns: only 5xx, timeouts and the 4004/4009/4010 limits
     * are worth retrying, so an unrecognised rejection waits for the user too.
     *
     * @param  array<string, mixed>  $data
     */
    private function permanentLoginErrorCode(array $data): ?int
    {
        $code = $data['code'] ?? null;
        if (is_int($code) && isset(self::PERMANENT_LOGIN_ERRORS[$code])) {
            return $code;
        }

        $byResponse = array_search($data['response'] ?? null, self::PERMANENT_LOGIN_ERRORS, true);
        if ($byResponse !== false) {
            return $byResponse;
        }

        return is_numeric($code) && (int) $code !== 0 ? (int) $code : null;
    }

    /**
     * Actionable, credential-free explanation of a permanent /token rejection.
     *
     * @param  array<string, mixed>  $data
     */
    private function permanentLoginErrorMessage(int $code, array $data): string
    {
        $expiredOn = is_numeric($data['accountExpiration'] ?? null)
            ? ' on '.Carbon::createFromTimestamp((int) $data['accountExpiration'], 'UTC')->toFormattedDateString()
            : '';

        return match ($code) {
            self::ACCOUNT_EXPIRED_CODE => "Your SchedulesDirect account expired{$expiredOn}".'. Renew it at schedulesdirect.org, then use "Retry SchedulesDirect Login" (or update the credentials) to resume syncing.',
            self::INVALID_HASH_CODE => 'SchedulesDirect rejected the password format. Update the credentials to resume syncing.',
            self::INVALID_USER_CODE => 'SchedulesDirect rejected the username or password. Update the credentials to resume syncing.',
            self::JSON_ACCESS_DISABLED_CODE => 'SchedulesDirect has disabled API access for this account. Contact SchedulesDirect support, then use "Retry SchedulesDirect Login" to resume syncing.',
            self::APPLICATION_DISABLED_CODE => 'SchedulesDirect has disabled access for this application. Contact SchedulesDirect support, then use "Retry SchedulesDirect Login" to resume syncing.',
            self::ACCOUNT_INACTIVE_CODE => 'Your SchedulesDirect account is inactive. Check it at schedulesdirect.org, then use "Retry SchedulesDirect Login" to resume syncing.',
            default => 'SchedulesDirect rejected the login: '.($data['message'] ?? $data['response'] ?? 'Unknown error')." (code {$code}). Check the account at schedulesdirect.org, then use \"Retry SchedulesDirect Login\" to resume syncing.",
        };
    }

    /**
     * Record a permanent rejection and throw it. Also used by the image proxy,
     * since /image returns ACCOUNT_EXPIRED (4001) once the account lapses.
     *
     * @param  array<string, mixed>  $data  the response body carrying the rejection
     *
     * @throws SchedulesDirectAuthBlockedException always
     */
    public function rejectLogin(Epg $epg, int $code, array $data): never
    {
        $message = $this->permanentLoginErrorMessage($code, $data);
        $this->blockAccount($epg, $code, $message);

        throw new SchedulesDirectAuthBlockedException($message, $code);
    }

    /**
     * Discard a token Schedules Direct reported as expired (4006) or missing,
     * from every EPG that stored it (siblings share one token per account), so
     * the next authentication requests a fresh one instead of reusing it.
     */
    public function forgetToken(?string $token): void
    {
        if (! $token) {
            return;
        }

        Epg::query()->where('sd_token', $token)->update(['sd_token' => null, 'sd_token_expires_at' => null]);
    }

    /**
     * Handle TOKEN_EXPIRED (4006) from any endpoint: discard the token everywhere
     * it is stored and throw, so syncEpgData() logs in once and retries the sync.
     *
     * @param  array<string, mixed>  $body  the 4006 response body
     *
     * @throws SchedulesDirectTokenExpiredException always
     */
    private function throwTokenExpired(?string $token, array $body, string $endpoint): never
    {
        $storedExpiry = $this->currentEpg?->sd_token_expires_at;

        $this->forgetToken($token);
        if ($this->currentEpg && $this->currentEpg->sd_token === $token) {
            $this->currentEpg->forceFill(['sd_token' => null, 'sd_token_expires_at' => null])->syncOriginalAttributes(['sd_token', 'sd_token_expires_at']);
        }

        Log::warning('SchedulesDirect token expired (4006); cleared stored token', [
            'endpoint' => $endpoint,
            'epg_id' => $this->currentEpg?->id,
            'stored_expires_at' => $storedExpiry?->toIso8601String(),
            // A large gap between these means the local clock disagrees with SD's.
            'server_time' => $body['serverTime'] ?? null,
            'local_time' => now()->getTimestamp(),
        ]);

        throw new SchedulesDirectTokenExpiredException('SchedulesDirect token expired (Code: 4006)');
    }

    /**
     * Record a permanent /token rejection so no further login is attempted until
     * the user acts. Account-level rejections block every EPG on the provider
     * account; a bad username or password only blocks the rows sending those
     * same credentials, so a mistyped sibling cannot block a working EPG.
     */
    private function blockAccount(Epg $epg, int $code, string $message): void
    {
        $this->updateAccount(
            $epg,
            [
                'sd_token' => null,
                'sd_token_expires_at' => null,
                'sd_auth_blocked_code' => $code,
                'sd_auth_blocked_message' => $message,
            ],
            in_array($code, self::CREDENTIAL_LOGIN_ERRORS, true)
                ? fn ($query) => $query->where('sd_password', $epg->sd_password)
                : null,
        );

        Log::warning('SchedulesDirect permanently rejected the login; scheduled syncs stopped until the user acts', [
            'epg_id' => $epg->id,
            'code' => $code,
        ]);
    }

    /**
     * Lift a recorded permanent rejection from every EPG on this provider
     * account, so the next sync tries to log in again. Used by the "Retry
     * SchedulesDirect Login" action once the user has fixed the account.
     */
    public function clearAuthBlock(Epg $epg): void
    {
        $this->updateAccount(
            $epg,
            ['sd_auth_blocked_code' => null, 'sd_auth_blocked_message' => null],
            fn ($query) => $query->whereNotNull('sd_auth_blocked_code'),
        );
    }

    /**
     * Enter the capped exponential backoff (1, 2, 4 ... 60 minutes) after a
     * server error, timeout or unrecognised failure. Shared by every EPG on the
     * provider account, like the login cooldown.
     */
    private function beginBackoff(Epg $epg): Carbon
    {
        $attempts = $epg->sd_backoff_attempts + 1;
        $minutes = min(2 ** min($attempts - 1, 6), self::BACKOFF_MAX_MINUTES);
        $retryAt = now()->addMinutes($minutes);

        $this->updateAccount($epg, [
            'sd_login_cooldown_until' => $retryAt,
            'sd_cooldown_reason' => SchedulesDirectRateLimitException::REASON_BACKOFF,
            'sd_backoff_attempts' => $attempts,
        ]);

        Log::warning('SchedulesDirect request failed; backing off', [
            'epg_id' => $epg->id,
            'attempt' => $attempts,
            'retry_at' => $retryAt->toIso8601String(),
        ]);

        return $retryAt;
    }

    /**
     * Write the given attributes to every EPG on this provider account and mirror
     * them onto the in-memory model as already persisted. $constrain narrows which
     * rows are written, so rows already in the target state keep their updated_at.
     *
     * @param  array<string, mixed>  $attributes
     * @return int the number of rows updated
     */
    private function updateAccount(Epg $epg, array $attributes, ?Closure $constrain = null): int
    {
        $updated = Epg::query()
            ->schedulesDirectAccount((string) $epg->sd_username, $epg->user_id)
            ->when($constrain, $constrain)
            ->update($attributes);

        $epg->forceFill($attributes)->syncOriginalAttributes(array_keys($attributes));

        return $updated;
    }

    /**
     * When a login cooldown for $reason ends: 15 minutes for an account lockout
     * (4004), otherwise 24 hours, since the 4009/4010 limits count over a rolling
     * 24 hour window.
     */
    private function loginCooldownEndsAt(string $reason): Carbon
    {
        return $reason === SchedulesDirectRateLimitException::REASON_ACCOUNT_LOCKOUT
            ? now()->addMinutes(self::ACCOUNT_LOCKOUT_MINUTES)
            : now()->addHours(self::LOGIN_LIMIT_COOLDOWN_HOURS);
    }

    /**
     * Enter a cooldown after a 4004/4009/4010 rejection (see loginCooldownEndsAt()).
     * The limit is enforced by the provider per account, so every EPG that shares
     * this login is fenced, not just the one that hit it. An already-active
     * cooldown is never pushed forward, so attempts that are locally suppressed
     * during the window cannot extend it.
     */
    private function beginLoginCooldown(Epg $epg, string $reason): Carbon
    {
        if ($active = $epg->activeSchedulesDirectAccountCooldownUntil()) {
            return $active;
        }

        $retryAt = $this->loginCooldownEndsAt($reason);

        $fenced = $this->updateAccount($epg, ['sd_login_cooldown_until' => $retryAt, 'sd_cooldown_reason' => $reason, 'sd_backoff_attempts' => 0]);

        Log::warning('SchedulesDirect login limit reached; entering cooldown', [
            'epg_id' => $epg->id,
            'reason' => $reason,
            'epgs_fenced' => $fenced,
            'retry_at' => $retryAt->toIso8601String(),
        ]);

        return $retryAt;
    }

    /**
     * Get server status
     */
    public function getStatus(string $token): array
    {
        $response = $this->makeRequest('GET', '/status', [], $token);

        return $response->json();
    }

    /**
     * Return the maximum number of lineups allowed for this account from the /status endpoint.
     * Falls back to 4 (the default for most accounts) if the value cannot be determined.
     */
    public function getAccountMaxLineups(string $token): int
    {
        try {
            $status = $this->getStatus($token);

            return (int) ($status['account']['maxLineups'] ?? 4);
        } catch (Exception) {
            return 4;
        }
    }

    /**
     * Get available countries
     * Results are cached for 5 minutes
     */
    public function getCountries(): array
    {
        return Cache::remember('schedules_direct_countries', 300, function () {
            $response = Http::withHeaders([
                'User-Agent' => self::$USER_AGENT,
            ])->get(self::BASE_URL.'/'.self::API_VERSION.'/available/countries');

            if ($response->failed()) {
                throw new Exception('Failed to get countries from SchedulesDirect');
            }

            return $response->json();
        });
    }

    /**
     * Get headends for a postal code
     */
    public function getHeadends(string $token, string $country, string $postalCode): array
    {
        $response = $this->makeRequest('GET', '/headends', [
            'country' => $country,
            'postalcode' => $postalCode,
        ], $token);

        return $response->json();
    }

    /**
     * Preview a lineup
     */
    public function previewLineup(string $token, string $lineupId): array
    {
        $response = $this->makeRequest('GET', "/lineups/preview/{$lineupId}", [], $token);

        return $response->json();
    }

    /**
     * Get lineups currently added to the account
     */
    public function getAccountLineups(string $token): array
    {
        $response = $this->makeRequest('GET', '/lineups', [], $token);

        return $response->json();
    }

    /**
     * Add a lineup to the account
     */
    public function addLineup(string $token, string $lineupId): array
    {
        try {
            $response = $this->makeRequest('PUT', "/lineups/{$lineupId}", [], $token);

            return $response->json();
        } catch (Exception $e) {
            match ($e->getCode()) {
                self::LINEUP_ALREADY_IN_ACCOUNT_CODE => null, // idempotent - already added
                self::MAX_LINEUPS_CODE => throw new Exception(
                    'Your SchedulesDirect account has reached the maximum number of allowed lineups. Remove an existing lineup before adding a new one.',
                    self::MAX_LINEUPS_CODE,
                    $e
                ),
                self::TOO_MANY_LINEUP_CHANGES_CODE => throw new Exception(
                    'You have exceeded the daily limit of 6 lineup changes on your SchedulesDirect account. Please try again tomorrow.',
                    self::TOO_MANY_LINEUP_CHANGES_CODE,
                    $e
                ),
                default => throw $e,
            };

            return ['code' => 0, 'message' => 'Lineup already in account'];
        }
    }

    /**
     * Remove a lineup from the account
     */
    public function removeLineup(string $token, string $lineupId): array
    {
        try {
            $response = $this->makeRequest('DELETE', "/lineups/{$lineupId}", [], $token);

            return $response->json();
        } catch (Exception $e) {
            match ($e->getCode()) {
                self::LINEUP_NOT_IN_ACCOUNT_CODE => null, // idempotent - already removed
                self::TOO_MANY_LINEUP_CHANGES_CODE => throw new Exception(
                    'You have exceeded the daily limit of 6 lineup changes on your SchedulesDirect account. Please try again tomorrow.',
                    self::TOO_MANY_LINEUP_CHANGES_CODE,
                    $e
                ),
                default => throw $e,
            };

            return ['code' => 0, 'message' => 'Lineup not in account'];
        }
    }

    /**
     * Return all account lineups as a keyed options array suitable for Filament Select fields.
     * Authenticates if the EPG token is missing or expired.
     *
     * @return array<string, string> lineup_id => "Name (transport)"
     */
    public function getAccountLineupsAsOptions(Epg $epg): array
    {
        if (! $epg->hasValidSchedulesDirectToken()) {
            $this->authenticateFromEpg($epg);
            $epg->refresh();
        }

        $userLineups = $this->getUserLineups($epg->sd_token);

        return collect($userLineups['lineups'] ?? [])
            ->mapWithKeys(fn ($lineup) => [$lineup['lineup'] => "{$lineup['name']} - {$lineup['lineup']} ({$lineup['transport']})"])
            ->all();
    }

    /**
     * Remove a specific lineup from the EPG's SD account, re-authenticating if needed.
     */
    public function removeLineupFromEpg(Epg $epg, string $lineupId): void
    {
        if (! $epg->hasValidSchedulesDirectToken()) {
            $this->authenticateFromEpg($epg);
            $epg->refresh();
        }

        $this->removeLineup($epg->sd_token, $lineupId);
    }

    /**
     * Remove the lineups configured on the EPG from the SD account, skipping any
     * lineup another EPG on the same SD account still uses.
     */
    public function removeConfiguredLineups(Epg $epg): void
    {
        $lineupsInUse = Epg::query()
            ->schedulesDirectAccount((string) $epg->sd_username, $epg->user_id)
            ->whereKeyNot($epg->getKey())
            ->pluck('sd_lineup_ids')
            ->flatten()
            ->all();

        foreach (array_diff($epg->sd_lineup_ids ?? [], $lineupsInUse) as $lineupId) {
            $this->removeLineupFromEpg($epg, $lineupId);
        }
    }

    /**
     * Get lineup details including stations
     */
    public function getLineup(string $token, string $lineupId): array
    {
        $response = $this->makeRequest('GET', "/lineups/{$lineupId}", [], $token);

        return $response->json();
    }

    /**
     * Get user's lineups
     */
    public function getUserLineups(string $token): array
    {
        $response = $this->makeRequest('GET', '/lineups', [], $token);

        return $response->json();
    }

    /**
     * Whether a failed request is worth repeating: a timeout or connection error,
     * or a 5xx response. A 4xx response carries an SD error code that a repeat
     * cannot change.
     */
    private static function isTransientFailure(Throwable $exception): bool
    {
        return ! $exception instanceof RequestException || $exception->response->serverError();
    }

    /**
     * Make authenticated request to SchedulesDirect API with improved error handling
     */
    private function makeRequest(string $method, string $endpoint, array $data = [], ?string $token = null): Response
    {
        $headers = $this->buildHeaders($token);
        $url = self::BASE_URL.'/'.self::API_VERSION.$endpoint;

        // Configure timeout based on endpoint and data size
        $timeout = self::DEFAULT_TIMEOUT;
        if (str_contains($endpoint, '/schedules/md5')) {
            $timeout = 45; // Hash requests are faster but still need time
        } elseif (str_contains($endpoint, '/schedules')) {
            $timeout = self::SCHEDULES_TIMEOUT;
        } elseif (str_contains($endpoint, '/programs')) {
            $dataSize = is_array($data) ? count($data) : 0;
            // Scale timeout based on data size for program requests
            if ($dataSize > 1000) {
                $timeout = 300; // 5 minutes for very large batches
            } elseif ($dataSize > 500) {
                $timeout = 180; // 3 minutes for large batches
            } else {
                $timeout = 90; // 1.5 minutes for medium batches
            }
        }

        $request = Http::withHeaders($headers)
            ->timeout($timeout)
            // Basic retry with 1 second delay for timeouts and 5xx only: a 4xx carries an SD
            // error code that repeating the request cannot change. A failed response is returned
            // (not thrown) so that code reaches the error handling below instead of being lost.
            ->retry(2, 1000, self::isTransientFailure(...), throw: false)
            ->withOptions([
                'verify' => true,
                'stream' => false, // Disable streaming to prevent memory issues
                'max_redirects' => 3,
                'allow_redirects' => ['strict' => true],
            ]);

        Log::debug('Making SchedulesDirect API request', [
            'method' => $method,
            'endpoint' => $endpoint,
            'timeout' => $timeout,
            'data_size' => is_array($data) ? count($data) : 0,
            'has_token' => ! empty($token),
        ]);
        try {
            $startTime = microtime(true);
            if ($method === 'GET' && ! empty($data)) {
                $url .= '?'.http_build_query($data);
                $response = $request->get($url);
            } elseif ($method === 'POST') {
                $response = $request->post($url, $data);
            } elseif ($method === 'PUT') {
                $response = $request->put($url, $data);
            } else {
                $response = $request->send($method, $url, ['json' => $data]);
            }
            $duration = round(microtime(true) - $startTime, 2);
            Log::debug('SchedulesDirect API request completed', [
                'method' => $method,
                'endpoint' => $endpoint,
                'duration_seconds' => $duration,
                'status_code' => $response->status(),
                'response_size' => strlen($response->body()),
            ]);
        } catch (Exception $e) {
            Log::error('SchedulesDirect API request failed', [
                'method' => $method,
                'endpoint' => $endpoint,
                'timeout' => $timeout,
                'error' => $e->getMessage(),
                'error_class' => get_class($e),
            ]);
            throw new SchedulesDirectServerException("SchedulesDirect API request failed: {$e->getMessage()}", 0, $e);
        }
        // Check response body for error codes (API may return error codes in successful HTTP responses)
        $body = $response->json();
        $responseCode = $body['code'] ?? null;

        // Handle code 2055: debug not enabled - disable sd_debug and retry without debug header
        if ($responseCode === self::DEBUG_NOT_ENABLED_CODE) {
            $this->handleDebugNotEnabledError();

            // Retry the request without the debug header
            Log::debug('Retrying request without debug header', [
                'method' => $method,
                'endpoint' => $endpoint,
            ]);

            $headers = $this->buildHeaders($token);
            $request = Http::withHeaders($headers)
                ->timeout($timeout)
                ->retry(2, 1000, self::isTransientFailure(...), throw: false)
                ->withOptions([
                    'verify' => true,
                    'stream' => false,
                    'max_redirects' => 3,
                    'allow_redirects' => ['strict' => true],
                ]);

            if ($method === 'GET' && ! empty($data)) {
                $response = $request->get($url);
            } elseif ($method === 'POST') {
                $response = $request->post($url, $data);
            } elseif ($method === 'PUT') {
                $response = $request->put($url, $data);
            } else {
                $response = $request->send($method, $url, ['json' => $data]);
            }

            $body = $response->json();
            $responseCode = $body['code'] ?? null;
        }

        // Token expired mid-request (code 4006): discard the stored token so the
        // next attempt re-authenticates, and let the caller perform exactly one
        // controlled retry. Checked before the generic failure branch because
        // Schedules Direct may return this on either an HTTP 4xx or a 200.
        if ($responseCode === self::TOKEN_EXPIRED_CODE) {
            $this->throwTokenExpired($token, is_array($body) ? $body : [], $endpoint);
        }

        // SD can report errors in an HTTP 200 body, so a non-zero code or a non-JSON body is a failure too
        $invalidBody = ! is_array($body);
        if ($response->failed() || $invalidBody || (is_numeric($responseCode) && (int) $responseCode !== 0)) {
            $message = $invalidBody ? 'Invalid response body' : ($body['message'] ?? $body['response'] ?? 'Unknown error');
            $code = $responseCode ?? $response->status();

            Log::error('SchedulesDirect API error response', [
                'method' => $method,
                'endpoint' => $endpoint,
                'status' => $response->status(),
                'code' => $code,
                'message' => $message,
                'full_response' => $response->body(),
            ]);
            if ($response->serverError() || (is_array($body) && $this->isServiceOffline($body))) {
                throw new SchedulesDirectServerException("SchedulesDirect API error: {$message} (Code: {$code})", (int) $code);
            }
            throw new Exception("SchedulesDirect API error: {$message} (Code: {$code})", (int) $code);
        }

        return $response;
    }
}
