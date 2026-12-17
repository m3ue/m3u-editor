<?php

namespace App\Support;

use App\Models\PlaylistProfile;

class ProviderRequestScope
{
    /**
     * Calls without a usable provider retain the legacy shared limit.
     *
     * @param  string|array{url?: string, username?: string, password?: string}|null  $provider
     */
    public static function key(string|array|null $provider): string
    {
        $prefix = 'provider_concurrent_requests';
        $config = is_string($provider) ? self::credentialsFromUrl($provider) : $provider;
        $parts = parse_url($config['url'] ?? '');

        if (! is_array($parts) || empty($parts['scheme']) || empty($parts['host'])) {
            return $prefix;
        }

        $scheme = strtolower($parts['scheme']);
        $port = $parts['port'] ?? null;
        if (($scheme === 'http' && $port === 80) || ($scheme === 'https' && $port === 443)) {
            $port = null;
        }
        $origin = $scheme.'://'.strtolower($parts['host']).($port === null ? '' : ':'.$port);

        // Neither credentials nor provider URLs should appear in cache keys or logs.
        return $prefix.':'.hash_hmac('sha256', serialize([
            $origin,
            $config['username'] ?? null,
            $config['password'] ?? null,
        ]), (string) config('app.key'));
    }

    /** @return array{url: string, username?: string, password?: string} */
    private static function credentialsFromUrl(string $url): array
    {
        $parts = parse_url($url);
        if (! is_array($parts)) {
            return ['url' => $url];
        }

        parse_str($parts['query'] ?? '', $query);
        if (isset($query['username']) || isset($query['password'])) {
            // parse_str already decodes query credentials; do not decode them twice.
            return is_string($query['username'] ?? null) && is_string($query['password'] ?? null)
                ? ['url' => $url, 'username' => $query['username'], 'password' => $query['password']]
                : ['url' => $url];
        }

        if (isset($parts['user'], $parts['pass'])) {
            return ['url' => $url, 'username' => rawurldecode($parts['user']), 'password' => rawurldecode($parts['pass'])];
        }

        $normalisedUrl = isset($parts['scheme']) ? strtolower($parts['scheme']).substr($url, strlen($parts['scheme'])) : $url;
        $credentials = PlaylistProfile::parseStreamCredentials($normalisedUrl) ?? PlaylistProfile::parseM3uUrlCredentials($normalisedUrl);
        if ($credentials !== null) {
            $credentials['username'] = rawurldecode($credentials['username']);
            $credentials['password'] = rawurldecode($credentials['password']);

            return $credentials;
        }

        // Unknown token schemes and public feeds share their origin's limit.
        return ['url' => $url];
    }
}
