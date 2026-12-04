<?php

namespace Tests\Support;

use App\Models\Channel;
use App\Models\Episode;
use App\Models\MediaServerIntegration;
use App\Models\MediaSourceMatch;
use App\Models\Playlist;

/**
 * The media_source_matches row the Rust worker's rebuild (`playlist.media-source-match`, checked
 * by the media-match parity suite) leaves for a provider movie or episode and the media server
 * item it shares an external id with: none when the playlist doesn't prefer media server
 * sources, since the rebuild clears them then.
 */
class MediaSourceMatches
{
    public static function link(Playlist $provider, Channel|Episode $item, Channel|Episode $media, MediaServerIntegration $integration, string $matchKey = 'tmdb'): void
    {
        if (! $provider->prefer_media_server_sources) {
            return;
        }

        MediaSourceMatch::query()->create([
            'playlist_id' => $provider->id,
            'media_server_integration_id' => $integration->id,
            'channel_id' => $item instanceof Channel ? $item->id : null,
            'episode_id' => $item instanceof Episode ? $item->id : null,
            'media_channel_id' => $media instanceof Channel ? $media->id : null,
            'media_episode_id' => $media instanceof Episode ? $media->id : null,
            'match_key' => $matchKey,
        ]);
    }
}
