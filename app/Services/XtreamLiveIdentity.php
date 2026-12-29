<?php

namespace App\Services;

use App\Models\Channel;
use App\Models\Playlist;
use App\Models\PlaylistAuth;

final class XtreamLiveIdentity
{
    public static function supportsPlaylist(mixed $playlist): bool
    {
        return $playlist instanceof Playlist && ! $playlist->is_network_playlist && ! $playlist->profiles_enabled;
    }

    public static function source(Channel $channel): ?string
    {
        if ($channel->is_vod || $channel->network_id !== null || $channel->aio_integration_id !== null) {
            return null;
        }

        $url = $channel->url_custom ?? $channel->url;

        return is_string($url) && in_array(parse_url($url, PHP_URL_SCHEME), ['http', 'https'], true)
            && parse_url($url, PHP_URL_HOST) ? $url : null;
    }

    public static function reference(Channel $channel, Playlist $playlist, ?PlaylistAuth $playlistAuth): ?string
    {
        $id = $channel->getAttribute('xtream_live_id');
        if (! is_string($id) || self::source($channel) === null) {
            return null;
        }

        // This is a stable namespace, not a credential. Playback still authenticates
        // and checks current playlist membership before verifying it.
        $scope = implode(':', ['xtream-live-v1', $playlist->uuid, $playlist->user_id, $playlistAuth === null ? 'owner' : $playlistAuth->id, $id]);

        return $id.'-'.hash_hmac('sha256', $scope, (string) config('app.key'));
    }
}
