<?php

namespace App\Services;

use App\Facades\PlaylistFacade;
use App\Models\CustomPlaylist;
use App\Models\MergedPlaylist;
use App\Models\Playlist;
use App\Models\PlaylistAlias;
use App\Models\PlaylistAuth;
use Illuminate\Contracts\Encryption\DecryptException;
use Illuminate\Support\Facades\Crypt;

/**
 * Ties what the Dispatcharr API hands out to the login it was handed to, so
 * tokens and stream URLs stop working with that login.
 *
 * A stream URL takes no other credentials, so its UUID-shaped id is the channel
 * and the login, encrypted with the app key: one AES-256 block of the login's
 * kind (1 byte), its id (5), the channel's id (5) and a fingerprint of the
 * username and password (5). The same login always gets the same ids, since
 * clients keep them.
 *
 * A login is the result of PlaylistService::authenticate():
 * [playlist, method, username, password, playlist auth id].
 */
class DispatcharrLoginService
{
    private const PLAYLIST_AUTH = 1;

    private const ALIAS_AUTH = 2;

    /**
     * The owner's default login, one per playlist type.
     */
    private const DEFAULT_LOGINS = [
        3 => Playlist::class,
        4 => CustomPlaylist::class,
        5 => MergedPlaylist::class,
        6 => PlaylistAlias::class,
    ];

    private const CIPHER = 'aes-256-ecb';

    /**
     * @return array<int, mixed>|null
     */
    public function authenticate(string $username, string $password): ?array
    {
        $login = PlaylistFacade::authenticate($username, $password);

        return $login && $login[1] !== 'none' ? $login : null;
    }

    /**
     * The claim a token carries its login in.
     *
     * @param  array<int, mixed>  $login
     */
    public function claim(array $login): string
    {
        return Crypt::encryptString(json_encode([$login[2], $login[3]]));
    }

    /**
     * The login a token was issued to, while it still works.
     *
     * @param  array<string, mixed>  $payload
     * @return array<int, mixed>|null
     */
    public function fromPayload(array $payload): ?array
    {
        try {
            $credentials = json_decode(Crypt::decryptString((string) ($payload['login'] ?? '')), true);
        } catch (DecryptException) {
            return null;
        }

        return is_array($credentials) && count($credentials) === 2 ? $this->authenticate(...$credentials) : null;
    }

    /**
     * The id a login's stream URL has for a channel.
     *
     * @param  array<int, mixed>  $login
     */
    public function streamId(array $login, int $channelId): string
    {
        [$kind, $loginId] = $this->identity($login);

        $block = pack('C', $kind)
            .substr(pack('J', $loginId), 3)
            .substr(pack('J', $channelId), 3)
            .$this->fingerprint($login[2], $login[3]);
        $hex = bin2hex(openssl_encrypt($block, self::CIPHER, $this->cipherKey(), OPENSSL_RAW_DATA | OPENSSL_ZERO_PADDING));

        return implode('-', [
            substr($hex, 0, 8),
            substr($hex, 8, 4),
            substr($hex, 12, 4),
            substr($hex, 16, 4),
            substr($hex, 20),
        ]);
    }

    /**
     * The login a stream id was given to, while it still works, and the channel it names.
     *
     * @return array{0: array<int, mixed>, 1: int}|null
     */
    public function resolveStreamId(string $streamId): ?array
    {
        $bytes = hex2bin(str_replace('-', '', $streamId));
        $block = openssl_decrypt($bytes, self::CIPHER, $this->cipherKey(), OPENSSL_RAW_DATA | OPENSSL_ZERO_PADDING);
        $kind = ord($block[0]);
        $loginId = $this->number(substr($block, 1, 5));
        $channelId = $this->number(substr($block, 6, 5));
        $fingerprint = substr($block, 11);

        foreach ($this->currentCredentials($kind, $loginId) as [$username, $password]) {
            if (! hash_equals($this->fingerprint($username, $password), $fingerprint)) {
                continue;
            }

            $login = $this->authenticate($username, $password);
            if ($login && $this->identity($login) === [$kind, $loginId]) {
                return [$login, $channelId];
            }
        }

        return null;
    }

    /**
     * @param  array<int, mixed>  $login
     * @return array{0: int, 1: int}
     */
    private function identity(array $login): array
    {
        return match ($login[1]) {
            'playlist_auth' => [self::PLAYLIST_AUTH, (int) $login[4]],
            'alias_auth' => [self::ALIAS_AUTH, (int) $login[0]->id],
            default => [(int) array_search($login[0]::class, self::DEFAULT_LOGINS, true), (int) $login[0]->id],
        };
    }

    /**
     * The usernames and passwords a login can be made with now.
     *
     * @return list<array{0: string, 1: string}>
     */
    private function currentCredentials(int $kind, int $loginId): array
    {
        if ($kind === self::PLAYLIST_AUTH || $kind === self::ALIAS_AUTH) {
            $login = $kind === self::PLAYLIST_AUTH ? PlaylistAuth::find($loginId) : PlaylistAlias::find($loginId);

            return $login ? [[(string) $login->username, (string) $login->password]] : [];
        }

        $playlist = isset(self::DEFAULT_LOGINS[$kind]) ? self::DEFAULT_LOGINS[$kind]::with('user')->find($loginId) : null;
        if (! $playlist?->user) {
            return [];
        }

        return array_map(
            fn (string $password): array => [(string) $playlist->user->getAttribute('name'), $password],
            array_filter([$playlist->getDefaultAuthPassword(), $playlist->getInternalAuthToken()], filled(...)),
        );
    }

    private function fingerprint(string $username, string $password): string
    {
        return substr($this->hmac("dispatcharr-login:{$username}\0{$password}"), 0, 5);
    }

    private function cipherKey(): string
    {
        return $this->hmac('dispatcharr-stream-id');
    }

    private function hmac(string $data): string
    {
        $key = (string) config('app.key');

        return hash_hmac('sha256', $data, str_starts_with($key, 'base64:') ? base64_decode(substr($key, 7)) : $key, true);
    }

    private function number(string $bytes): int
    {
        return unpack('J', "\0\0\0{$bytes}")[1];
    }
}
