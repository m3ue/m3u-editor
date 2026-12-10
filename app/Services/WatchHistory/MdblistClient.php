<?php

namespace App\Services\WatchHistory;

use Illuminate\Http\Client\ConnectionException;
use Illuminate\Http\Client\PendingRequest;
use Illuminate\Http\Client\Response;
use Illuminate\Support\Facades\Http;

/**
 * MDBList API. Signs in with the OAuth device flow (a public "Device Code
 * App", no client secret), like the M3U TV app's MdblistService.
 */
class MdblistClient extends WatchHistoryClient
{
    private const BASE_URL = 'https://api.mdblist.com';

    /**
     * Access tokens last 30 days; used when a token response omits `expires_in`.
     */
    private const DEFAULT_TOKEN_LIFETIME = 2592000;

    public function startDeviceAuth(): array
    {
        $this->ensureClientId();

        $response = $this->http()->asForm()->post('/oauth/device-authorization/', [
            'client_id' => $this->clientId(),
            'scope' => 'write',
        ]);

        if (! $response->successful()) {
            throw new WatchHistoryException(__('MDBList did not start the sign-in (HTTP :status).', ['status' => $response->status()]));
        }

        return [
            'device_code' => (string) $response->json('device_code'),
            'user_code' => (string) $response->json('user_code'),
            'verification_url' => (string) ($response->json('verification_uri_complete') ?: $response->json('verification_uri') ?: 'https://mdblist.com/oauth/device/'),
            'expires_in' => (int) ($response->json('expires_in') ?: 300),
            'interval' => (int) ($response->json('interval') ?: 5),
            // The device flow doesn't use PKCE.
            'code_verifier' => '',
        ];
    }

    public function pollDeviceAuth(string $deviceCode, string $codeVerifier): string
    {
        $response = $this->http()->asForm()->post('/oauth/token/', [
            'grant_type' => 'urn:ietf:params:oauth:grant-type:device_code',
            'client_id' => $this->clientId(),
            'device_code' => $deviceCode,
        ]);

        if ($response->successful()) {
            $this->saveTokens($response->json() ?? [], self::DEFAULT_TOKEN_LIFETIME);
            $this->saveAccountName();

            return 'connected';
        }

        return match ($response->json('error')) {
            'authorization_pending' => 'pending',
            'slow_down' => 'slow_down',
            'access_denied' => 'denied',
            default => 'expired',
        };
    }

    public function revoke(): void
    {
        $token = $this->integration->access_token;
        if (! $token || blank($this->clientId())) {
            return;
        }

        try {
            $this->http()->asForm()->post('/oauth/revoke_token/', [
                'client_id' => $this->clientId(),
                'token' => $token,
            ]);
        } catch (ConnectionException) {
            // Best effort: the local tokens are cleared regardless.
        }
    }

    protected function refreshTokens(): void
    {
        $refreshToken = $this->integration->refresh_token;
        if (! $refreshToken) {
            $this->signOut(__('MDBList has no refresh token saved. Reconnect the account.'));
        }

        try {
            $response = $this->http()->asForm()->post('/oauth/token/', [
                'grant_type' => 'refresh_token',
                'client_id' => $this->clientId(),
                'refresh_token' => $refreshToken,
            ]);
        } catch (ConnectionException $exception) {
            throw new WatchHistoryException($exception->getMessage(), retryAfter: 60);
        }

        $this->handleRefreshResponse($response, self::DEFAULT_TOKEN_LIFETIME);
    }

    protected function fetchAccountName(): ?string
    {
        $response = $this->authorized(fn (string $token): Response => $this->http($token)->get('/user'));

        return $response->successful()
            ? ($response->json('username') ?: $response->json('name'))
            : null;
    }

    protected function http(?string $accessToken = null): PendingRequest
    {
        return Http::baseUrl(self::BASE_URL)
            ->acceptJson()
            ->asJson()
            ->timeout(30)
            ->withUserAgent($this->userAgent())
            ->when($accessToken, fn (PendingRequest $request) => $request->withToken($accessToken));
    }

    private function ensureClientId(): void
    {
        if (blank($this->clientId())) {
            throw new WatchHistoryException(__('No MDBList client id is configured. Set MDBLIST_CLIENT_ID to the client id of an MDBList "Device Code App".'));
        }
    }

    private function clientId(): string
    {
        return (string) config('services.mdblist.client_id');
    }
}
