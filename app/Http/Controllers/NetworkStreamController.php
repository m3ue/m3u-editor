<?php

namespace App\Http\Controllers;

use App\Models\MediaServerIntegration;
use App\Models\Network;
use App\Models\NetworkProgramme;
use App\Services\M3uProxyService;
use App\Support\PrivateNetworkGuard;
use Carbon\Carbon;
use Illuminate\Http\RedirectResponse;
use Illuminate\Http\Request;
use Illuminate\Support\Facades\Log;

/**
 * NetworkStreamController - Stream the currently-scheduled content for a Network.
 *
 * This controller finds the currently-airing programme and streams its content
 * from the media server, with optional seeking to the current position.
 */
class NetworkStreamController extends Controller
{
    /**
     * Stream the currently-airing content for a network.
     *
     * Route: /network/{network}/stream.{container}
     *
     * @param  string  $container  The container format (ts, mp4, mkv, etc.)
     */
    public function stream(Request $request, Network $network, string $container = 'ts'): RedirectResponse
    {
        if (! $network->enabled) {
            abort(404, 'Network is disabled');
        }

        // If there's no active broadcast, do not stream content
        if (! $network->isBroadcasting()) {
            abort(503, 'No active broadcast');
        }

        // Find the currently-airing programme
        $now = Carbon::now();
        $programme = NetworkProgramme::where('network_id', $network->id)
            ->where('start_time', '<=', $now)
            ->where('end_time', '>', $now)
            ->first();

        if (! $programme) {
            abort(404, 'No content currently scheduled');
        }

        $content = $programme->contentable;

        if (! $content) {
            abort(404, 'Programme content not found');
        }

        // Get the media server integration - try network first, then extract from content
        $integration = $network->mediaServerIntegration;

        if (! $integration) {
            // Try to get integration ID from content's cover URL or info
            $integrationId = $this->getIntegrationIdFromContent($content);
            if ($integrationId) {
                // The content's owner can write its cover URL, so it only names their own servers
                $integration = MediaServerIntegration::whereKey($integrationId)
                    ->where('user_id', $network->user_id)
                    ->first();
            }
        }

        if (! $integration) {
            abort(404, 'No media server integration configured');
        }

        // Get the media server item ID from the content
        $itemId = $this->getMediaServerItemId($content);

        if (! $itemId) {
            abort(404, 'Content has no media server item ID');
        }

        // Calculate the offset into the current programme
        $offsetSeconds = $programme->getCurrentOffsetSeconds();
        $offsetTicks = $offsetSeconds * 10_000_000; // Jellyfin/Emby use ticks (100ns intervals)

        // Build the media server stream URL. Jellyfin 12 removed the legacy
        // lowercase api_key query parameter, so Jellyfin uses the supported
        // ApiKey form there.
        $streamUrl = "{$integration->base_url}/Videos/{$itemId}/stream.{$container}";
        $params = [
            'static' => 'true',
            $integration->isJellyfin() ? 'ApiKey' : 'api_key' => $integration->api_key,
        ];

        // Add seek position if we're not at the start
        if ($offsetTicks > 0 && ! $request->has('noSeek')) {
            $params['StartTimeTicks'] = $offsetTicks;
        }

        $fullUrl = $streamUrl.'?'.http_build_query($params);

        abort_unless(
            PrivateNetworkGuard::serverUrlAllowed($integration, $fullUrl),
            403,
            "The media server's address is not allowed"
        );

        Log::debug('Streaming network content', [
            'network_id' => $network->id,
            'network_name' => $network->name,
            'programme_id' => $programme->id,
            'content_title' => $programme->title,
            'item_id' => $itemId,
            'offset_seconds' => $offsetSeconds,
            'container' => $container,
        ]);

        // Register the real Emby/Jellyfin URL with the m3u-proxy service and redirect the
        // client there. The proxy fetches the media server directly (never through PHP curl),
        // so the API token never touches this app's PHP-FPM workers for the stream duration
        // and never reaches the client either, since the client only ever sees the proxy URL.
        // The Jellyfin URL carries its own ApiKey token, so no auth header is registered
        // with the proxy: Jellyfin 12 rejects requests carrying more than one authorization
        // mechanism. Emby is unchanged.
        $proxyHeaders = $integration->isJellyfin()
            ? []
            : [['header' => 'X-Emby-Token', 'value' => $integration->api_key]];

        $proxyUrl = app(M3uProxyService::class)->createDirectStreamUrl(
            url: $fullUrl,
            headers: $proxyHeaders,
            format: 'raw',
            metadata: [
                'type' => 'network',
                'network_id' => (string) $network->id,
                'programme_id' => (string) $programme->id,
            ],
            ownerId: $integration->user_id,
        );

        return redirect($proxyUrl);
    }

    /**
     * Get info about the currently-airing programme.
     *
     * Route: /network/{network}/now-playing
     */
    public function nowPlaying(Network $network): array
    {
        if (! $network->enabled) {
            abort(404, 'Network is disabled');
        }

        $now = Carbon::now();
        $programme = NetworkProgramme::where('network_id', $network->id)
            ->where('start_time', '<=', $now)
            ->where('end_time', '>', $now)
            ->first();

        if (! $programme) {
            return [
                'status' => 'off_air',
                'message' => 'No content currently scheduled',
            ];
        }

        $content = $programme->contentable;

        return [
            'status' => 'on_air',
            'network' => [
                'id' => $network->id,
                'name' => $network->name,
                'channel_number' => $network->channel_number,
            ],
            'programme' => [
                'title' => $programme->title,
                'start_time' => $programme->start_time->toIso8601String(),
                'end_time' => $programme->end_time->toIso8601String(),
                'duration_seconds' => $programme->duration_seconds,
                'elapsed_seconds' => $programme->getCurrentOffsetSeconds(),
                'remaining_seconds' => max(0, $programme->end_time->diffInSeconds($now)),
            ],
            'content' => [
                'type' => $content ? class_basename($content) : null,
                'title' => $content->name ?? $content->title ?? 'Unknown',
            ],
        ];
    }

    /**
     * Generate a stream URL for a network.
     */
    public static function generateStreamUrl(Network $network, string $container = 'ts'): string
    {
        return url("/network/{$network->uuid}/stream.{$container}");
    }

    /**
     * Get the media server item ID from content.
     */
    protected function getMediaServerItemId($content): ?string
    {
        // Check for source_episode_id (for Episodes) or source_channel_id (for Channels)
        if (isset($content->source_episode_id)) {
            return (string) $content->source_episode_id;
        }

        if (isset($content->source_channel_id)) {
            return (string) $content->source_channel_id;
        }

        // Check info array for media server ID
        if (isset($content->info['media_server_id'])) {
            return (string) $content->info['media_server_id'];
        }

        // For channels that might store it differently
        if (isset($content->movie_data['movie_data']['id'])) {
            return (string) $content->movie_data['movie_data']['id'];
        }

        return null;
    }

    /**
     * Get the integration ID from content by parsing URLs or info.
     */
    protected function getIntegrationIdFromContent($content): ?int
    {
        // Try to extract from cover_big URL (e.g., /media-server/34/image/...)
        $coverUrl = $content->info['cover_big'] ?? $content->info['movie_image'] ?? null;
        if ($coverUrl && preg_match('#/media-server/(\d+)/#', $coverUrl, $matches)) {
            return (int) $matches[1];
        }

        // Try playlist's media server integration if content has a playlist
        if (isset($content->playlist_id) && $content->playlist) {
            $playlist = $content->playlist;
            if ($playlist->media_server_integration_id) {
                return $playlist->media_server_integration_id;
            }
        }

        return null;
    }
}
