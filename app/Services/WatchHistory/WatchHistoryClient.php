<?php

namespace App\Services\WatchHistory;

use App\Enums\WatchHistoryProvider;
use App\Models\WatchHistoryIntegration;
use App\Providers\VersionServiceProvider;
use Illuminate\Http\Client\ConnectionException;
use Illuminate\Http\Client\PendingRequest;
use Illuminate\Http\Client\Response;
use Illuminate\Support\Str;

/**
 * Talks to one Trakt, SIMKL or MDBList account for the panel: device
 * sign-in, token refresh, testing the connection and revoking it. Scrobbles
 * and history syncs run in the Rust app (`media::watch_history`). Ported
 * from the M3U TV app's TraktService / SimklService / MdblistService so both
 * sides behave alike.
 */
abstract class WatchHistoryClient
{
    public function __construct(protected WatchHistoryIntegration $integration) {}

    public static function make(WatchHistoryIntegration $integration): self
    {
        return match ($integration->provider) {
            WatchHistoryProvider::Trakt => new TraktClient($integration),
            WatchHistoryProvider::Simkl => new SimklClient($integration),
            WatchHistoryProvider::Mdblist => new MdblistClient($integration),
        };
    }

    /**
     * Start the device sign-in. The user enters `user_code` at
     * `verification_url`; pass `device_code` and `code_verifier` back to
     * pollDeviceAuth() until it reports 'connected'.
     *
     * @return array{device_code: string, user_code: string, verification_url: string, expires_in: int, interval: int, code_verifier: string}
     */
    abstract public function startDeviceAuth(): array;

    /**
     * Check once whether the user approved the code. On approval the tokens
     * and account name are saved to the integration.
     *
     * @return 'connected'|'pending'|'slow_down'|'expired'|'denied'
     */
    abstract public function pollDeviceAuth(string $deviceCode, string $codeVerifier): string;

    /**
     * Invalidate the tokens at the provider. Best effort: the local copy is
     * cleared either way.
     */
    abstract public function revoke(): void;

    abstract protected function refreshTokens(): void;

    abstract protected function fetchAccountName(): ?string;

    /**
     * A request to the service's API, authenticated when a token is given.
     */
    abstract protected function http(?string $accessToken = null): PendingRequest;

    /**
     * Confirm the saved sign-in still works by reading the account, which
     * also refreshes an expiring token. Returns the account name and saves
     * it. Throws a signed-out WatchHistoryException (and marks the account
     * Not connected) when the service rejects the sign-in.
     */
    public function testConnection(): string
    {
        $name = $this->fetchAccountName();

        if (blank($name)) {
            throw new WatchHistoryException(__(':provider did not return the account. Try again later.', [
                'provider' => $this->integration->provider->getLabel(),
            ]));
        }

        $this->integration->forceFill(['account_name' => $name, 'last_error' => null])->save();

        return $name;
    }

    public function integration(): WatchHistoryIntegration
    {
        return $this->integration;
    }

    /**
     * @return array{code_verifier: string, code_challenge: string}
     */
    protected function pkcePair(): array
    {
        $verifier = Str::random(64);
        $challenge = rtrim(strtr(base64_encode(hash('sha256', $verifier, true)), '+/', '-_'), '=');

        return ['code_verifier' => $verifier, 'code_challenge' => $challenge];
    }

    /**
     * Store a token response. The account name is looked up separately by
     * saveAccountName() once a sign-in completes.
     *
     * @param  array<string, mixed>  $data
     */
    protected function saveTokens(array $data, int $defaultLifetimeSeconds): void
    {
        $accessToken = (string) ($data['access_token'] ?? '');
        if ($accessToken === '') {
            throw new WatchHistoryException(__('The sign-in response had no access token.'));
        }

        $this->integration->forceFill([
            'access_token' => $accessToken,
            'refresh_token' => filled($data['refresh_token'] ?? null) ? $data['refresh_token'] : $this->integration->refresh_token,
            'token_expires_at' => now()->addSeconds((int) ($data['expires_in'] ?? $defaultLifetimeSeconds)),
            'last_error' => null,
        ])->save();
    }

    protected function saveAccountName(): void
    {
        try {
            $name = $this->fetchAccountName();
        } catch (WatchHistoryException|ConnectionException) {
            return;
        }

        if (filled($name)) {
            $this->integration->forceFill(['account_name' => $name])->save();
        }
    }

    /**
     * Refresh an access token that is about to expire.
     */
    protected function ensureFreshToken(): void
    {
        if (! $this->integration->isConnected()) {
            throw new WatchHistoryException(__('This account is not connected.'), signedOut: true);
        }

        $expiresAt = $this->integration->token_expires_at;
        if ($expiresAt && $expiresAt->lte(now()->addMinutes(5))) {
            $this->refreshTokens();
        }
    }

    /**
     * Send an authenticated request, refreshing and retrying once on a 401.
     *
     * @param  callable(string): Response  $send  Sends the request with the given access token
     */
    protected function authorized(callable $send): Response
    {
        $this->ensureFreshToken();

        try {
            $response = $send($this->integration->access_token);
            if ($response->status() === 401) {
                $this->refreshTokens();
                $response = $send($this->integration->access_token);
            }
        } catch (ConnectionException $exception) {
            throw new WatchHistoryException($exception->getMessage(), retryAfter: 60);
        }

        if ($response->status() === 401) {
            $this->signOutRejected();
        }

        return $response;
    }

    /**
     * Handle a refresh-token response: save new tokens, or sign out when the
     * provider rejected the refresh token. A network failure keeps the
     * session so the next attempt can try again.
     */
    protected function handleRefreshResponse(Response $response, int $defaultLifetimeSeconds): void
    {
        if ($response->successful()) {
            $this->saveTokens($response->json() ?? [], $defaultLifetimeSeconds);

            return;
        }

        if (in_array($response->status(), [400, 401, 403], true)) {
            $this->signOutRejected();
        }

        throw new WatchHistoryException(__(':provider could not refresh the sign-in (HTTP :status).', [
            'provider' => $this->integration->provider->getLabel(),
            'status' => $response->status(),
        ]), retryAfter: 300);
    }

    protected function signOut(string $reason): never
    {
        $this->integration->markSignedOut($reason);

        throw new WatchHistoryException($reason, signedOut: true);
    }

    protected function signOutRejected(): never
    {
        $this->signOut(__(':provider rejected the saved sign-in. Reconnect the account.', ['provider' => $this->integration->provider->getLabel()]));
    }

    protected function userAgent(): string
    {
        return 'M3U-Editor/'.VersionServiceProvider::getVersion();
    }
}
