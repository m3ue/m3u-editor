<?php

namespace App\Http\Controllers\Api;

use App\Facades\PlaylistFacade;
use App\Http\Controllers\Controller;
use App\Models\Channel;
use App\Models\Episode;
use App\Models\Network;
use App\Models\Playlist;
use App\Models\PlaylistProfile;
use App\Models\StreamProfile;
use App\Services\M3uProxyService;
use App\Services\MediaSourcePreferenceService;
use App\Services\NetworkBroadcastService;
use App\Services\PlaylistService;
use App\Services\ProfileService;
use App\Services\StreamHistoryRecorder;
use App\Services\StreamProfileRuleEvaluator;
use App\Settings\GeneralSettings;
use Exception;
use Illuminate\Http\JsonResponse;
use Illuminate\Http\Request;
use Illuminate\Support\Facades\Auth;
use Illuminate\Support\Facades\Log;
use Symfony\Component\HttpFoundation\RedirectResponse;
use Symfony\Component\HttpFoundation\Response;

class M3uProxyApiController extends Controller
{
    /**
     * Get the proxied URL for a channel and redirect
     *
     * @param  int  $id
     * @param  string|null  $uuid  Optional playlist UUID for context
     * @return Response|RedirectResponse
     */
    public function channel(Request $request, $id, $uuid = null)
    {
        $channel = Channel::query()->with([
            'playlist',
            'customPlaylist',
            'streamProfile',
        ])->findOrFail($id);

        [$channel, $uuid] = $this->preferMediaServerSource($request, $channel, $uuid);

        $username = $request->input('username', $request->header('X-Username'));
        $playlistAuthId = $request->input('playlist_auth_id') ? (int) $request->input('playlist_auth_id') : null;

        // If UUID provided, resolve that specific playlist (e.g., merged playlist)
        // Otherwise fall back to the channel's effective playlist
        if ($uuid) {
            $playlist = PlaylistFacade::resolvePlaylistByUuid($uuid);
            if (! $playlist) {
                return response()->json(['error' => 'Playlist not found'], 404);
            }
        } else {
            $playlist = $channel->getEffectivePlaylist();
        }

        // Load the stream profile relationships explicitly after getting the effective playlist
        // This ensures the relationship constraints are properly applied
        if ($playlist) {
            $playlist->load('streamProfile', 'vodStreamProfile');
        }

        // Channel-level profile takes priority over the playlist-level profile.
        // If neither is set, the stream is proxied directly without transcoding.
        // An adaptive profile (backend === 'adaptive') is unwrapped to its
        // concrete target via the channel's cached probe data.
        //
        // A client-selected profile (validated upstream in XtreamStreamController and
        // passed via request attributes) replaces the playlist-level default; the
        // channel-level profile still wins since it is pinned to make that specific
        // stream work (e.g. resolver profiles). 'none' means explicit direct proxy.
        $playlistProfile = $channel->is_vod ? $playlist->vodStreamProfile : $playlist->streamProfile;
        $clientProfile = $request->attributes->get('client_stream_profile');
        if ($clientProfile === 'none') {
            $playlistProfile = null;
        } elseif ($clientProfile !== null) {
            $profileId = (int) $clientProfile;
            $playlistProfile = StreamProfile::where('id', $profileId)
                ->where('user_id', $playlist->user_id)
                ->first();
        }
        $profile = $channel->streamProfile ?? $playlistProfile;
        $profile = app(StreamProfileRuleEvaluator::class)->unwrap($profile, $channel->stream_stats);

        $url = app(M3uProxyService::class)
            ->getChannelUrl(
                $playlist,
                $channel,
                $request,
                $profile,
                $username,
                $playlistAuthId
            );

        $response = redirect($this->appendClientId($url, $request));

        // Seeking catchup players re-request this URL for every Range probe; let them reuse
        // the redirect briefly so those probes go straight to the proxy stream.
        if (PlaylistService::isTimeshiftRequest($request)) {
            $response->setPrivate()->setMaxAge(M3uProxyService::TIMESHIFT_REDIRECT_MAX_AGE);
        }

        return $response;
    }

    /**
     * Get the proxied URL for an episode and redirect
     *
     * @param  int  $id
     * @param  string|null  $uuid  Optional playlist UUID for context
     * @return Response|RedirectResponse
     */
    public function episode(Request $request, $id, $uuid = null)
    {
        $episode = Episode::query()->with([
            'playlist',
        ])->findOrFail($id);

        [$episode, $uuid] = $this->preferMediaServerSource($request, $episode, $uuid);

        $username = $request->input('username', $request->header('X-Username'));
        $playlistAuthId = $request->input('playlist_auth_id') ? (int) $request->input('playlist_auth_id') : null;

        // If UUID provided, resolve that specific playlist (e.g., merged playlist)
        // Otherwise fall back to the episode's playlist
        if ($uuid) {
            $playlist = PlaylistFacade::resolvePlaylistByUuid($uuid);
            if (! $playlist) {
                return response()->json(['error' => 'Playlist not found'], 404);
            }
        } else {
            $playlist = $episode->playlist;
        }

        // Load the stream profile relationships explicitly after getting the playlist
        if ($playlist) {
            $playlist->load('streamProfile', 'vodStreamProfile');
        }

        // For Series, use the VOD stream profile if set.
        // A client-selected profile (validated upstream in XtreamStreamController and
        // passed via request attributes) replaces the playlist-level default;
        // 'none' means explicit direct proxy.
        $profile = $playlist->vodStreamProfile;
        $clientProfile = $request->attributes->get('client_stream_profile');
        if ($clientProfile === 'none') {
            $profile = null;
        } elseif ($clientProfile !== null) {
            $profileId = (int) $clientProfile;
            $profile = StreamProfile::where('id', $profileId)
                ->where('user_id', $playlist->user_id)
                ->first();
        }

        $url = app(M3uProxyService::class)
            ->getEpisodeUrl(
                $playlist,
                $episode,
                $profile,
                $username,
                $request,
                $playlistAuthId
            );

        return redirect($this->appendClientId($url, $request));
    }

    /**
     * Example player endpoint for channel using m3u-proxy
     *
     * @param  int  $id
     * @param  string|null  $uuid
     * @return RedirectResponse
     */
    public function channelPlayer(Request $request, $id, $uuid = null)
    {
        $channel = Channel::query()->with([
            'playlist',
            'customPlaylist',
            'streamProfile',
        ])->findOrFail($id);

        [$channel, $uuid] = $this->preferMediaServerSource($request, $channel, $uuid);

        if ($uuid) {
            $playlist = PlaylistFacade::resolvePlaylistByUuid($uuid);
        } else {
            $playlist = $channel->getEffectivePlaylist();
        }

        $username = $request->input('username', $request->header('X-Username'));
        $playlistAuthId = $request->input('playlist_auth_id') ? (int) $request->input('playlist_auth_id') : null;

        // Channel-level profile takes priority over the global in-app player default.
        // Playlist-level stream profiles are for external clients only — they should not
        // apply to the in-app floating/popout player. The global defaults (from Preferences >
        // In-App Player Transcoding) serve as the fallback when no channel-level profile is set.
        $settings = app(GeneralSettings::class);
        $globalProfileId = $channel->is_vod
            ? ($settings->default_vod_stream_profile_id ?? null)
            : ($settings->default_stream_profile_id ?? null);
        $profile = $channel->streamProfile
            ?? ($globalProfileId ? StreamProfile::find($globalProfileId) : null);
        $profile = app(StreamProfileRuleEvaluator::class)->unwrap($profile, $channel->stream_stats);

        $url = app(M3uProxyService::class)
            ->getChannelUrl(
                $playlist,
                $channel,
                $request,
                $profile,
                $username,
                $playlistAuthId
            );

        return redirect($this->appendClientId($url, $request));
    }

    /**
     * Example player endpoint for episode using m3u-proxy
     *
     * @param  int  $id
     * @param  string|null  $uuid
     * @return RedirectResponse
     */
    public function episodePlayer(Request $request, $id, $uuid = null)
    {
        $episode = Episode::query()->with([
            'playlist',
        ])->findOrFail($id);

        [$episode, $uuid] = $this->preferMediaServerSource($request, $episode, $uuid);

        if ($uuid) {
            $playlist = PlaylistFacade::resolvePlaylistByUuid($uuid);
        } else {
            $playlist = $episode->playlist;
        }

        $username = $request->input('username', $request->header('X-Username'));
        $playlistAuthId = $request->input('playlist_auth_id') ? (int) $request->input('playlist_auth_id') : null;

        // Use in-app player VOD transcoding profile (from Preferences > In-App Player Transcoding).
        // Playlist-level stream profiles are for external clients only — they should not
        // apply to the in-app floating/popout player.
        $settings = app(GeneralSettings::class);
        $profileId = $settings->default_vod_stream_profile_id ?? null;
        $profile = $profileId ? StreamProfile::find($profileId) : null;

        $url = app(M3uProxyService::class)
            ->getEpisodeUrl(
                $playlist,
                $episode,
                $profile,
                $username,
                $request,
                $playlistAuthId
            );

        return redirect($this->appendClientId($url, $request));
    }

    /**
     * Validate failover URLs for smart failover handling.
     * This endpoint is called by m3u-proxy during failover to get a viable failover URL
     * based on playlist capacity.
     *
     * Request format:
     * {
     *   "current_url": "http://example.com/stream",
     *   "metadata": {
     *      "id": 123,
     *      "type": "channel",
     *      "playlist_uuid": "abc-def-ghi",
     *   }
     * }
     *
     * "type" is "channel" (default, for backward compatibility) or "episode" —
     * routes to the matching Channel/ChannelFailover or Episode/EpisodeFailover
     * resolution path on M3uProxyService.
     *
     * @return JsonResponse
     */
    public function resolveFailoverUrl(Request $request)
    {
        try {
            $currentUrl = $request->input('current_url');
            $metadata = $request->input('metadata', []);
            $failoverCount = $request->input('current_failover_index', 0);
            $statusCode = $request->input('status_code');
            $id = $metadata['id'] ?? null;
            $type = $metadata['type'] ?? 'channel';
            $playlistUuid = $metadata['playlist_uuid'] ?? null;

            if (! ($id && $currentUrl)) {
                return response()->json([
                    'next_url' => null,
                    'error' => 'Missing metadata id or current_url',
                ], 400);
            }

            // Use the M3uProxyService to validate the failover URLs
            $service = app(M3uProxyService::class);
            $result = $type === 'episode'
                ? $service->resolveEpisodeFailoverUrl(
                    $id,
                    $playlistUuid,
                    $currentUrl,
                    index: $failoverCount,
                    statusCode: $statusCode ? (int) $statusCode : null,
                )
                : $service->resolveFailoverUrl(
                    $id,
                    $playlistUuid,
                    $currentUrl,
                    index: $failoverCount,
                    statusCode: $statusCode ? (int) $statusCode : null,
                );

            return response()->json($result);
        } catch (Exception $e) {
            Log::error('Error resolving failover', [
                'id' => $id ?? null,
                'type' => $type ?? null,
                'playlist_uuid' => $playlistUuid ?? null,
                'failover_index' => $failoverCount ?? null,
                'status_code' => $statusCode ?? null,
                'trace_id' => $request->input('trace_id', $request->header('X-Request-ID')),
                'exception_class' => $e::class,
                'exception_code' => $e->getCode(),
            ]);

            return response()->json([
                'next_url' => null,
                'error' => 'Validation failed: '.$e->getMessage(),
            ], 500);
        }
    }

    /**
     * Handle webhooks from m3u-proxy for real-time cache invalidation
     * and provider profile connection tracking
     */
    public function handleWebhook(Request $request)
    {
        $eventType = $request->input('event_type');
        $streamId = $request->input('stream_id');
        $data = $request->input('data', []);
        $metadata = $data['metadata'] ?? [];

        Log::info('Received m3u-proxy webhook', [
            'event_type' => $eventType,
            'stream_id' => $streamId,
            'type' => $data['type'] ?? $metadata['type'] ?? null,
            'channel_id' => $data['channel_id'] ?? $metadata['channel_id'] ?? $metadata['id'] ?? null,
            'episode_id' => $data['episode_id'] ?? $metadata['episode_id'] ?? null,
            'playlist_uuid' => $data['playlist_uuid'] ?? $metadata['playlist_uuid'] ?? null,
            'profile_id' => $metadata['profile_id'] ?? null,
            'provider_profile_id' => $metadata['provider_profile_id'] ?? null,
            'status' => $data['status'] ?? null,
            'trace_id' => $data['trace_id'] ?? $request->header('X-Request-ID'),
        ]);

        // Handle profile connection tracking if provider_profile_id is present
        if (isset($metadata['provider_profile_id'])) {
            $this->handleProfileConnectionTracking($eventType, $streamId, $metadata);
        }

        // Proxy > Watch History (a no-op unless turned on in Settings > Proxy)
        app(StreamHistoryRecorder::class)->handleWebhook($eventType, $streamId, $data);

        // Invalidate caches based on event type
        switch ($eventType) {
            case 'client_connected':
            case 'client_disconnected':
            case 'stream_started':
            case 'stream_stopped':
                $this->invalidateStreamCaches($data);
                break;
        }

        return response()->json(['status' => 'ok']);
    }

    protected function invalidateStreamCaches(array $data): void
    {
        // Invalidate playlist-specific cache if we have metadata
        if (isset($data['playlist_uuid'])) {
            M3uProxyService::invalidateMetadataCache('playlist_uuid', $data['playlist_uuid']);
        }

        // Invalidate channel-specific cache if we have channel metadata
        if (isset($data['type'], $data['id'])) {
            M3uProxyService::invalidateMetadataCache('type', $data['type']);
            // We might also want to invalidate specific channel caches?
        }

        Log::info('Cache invalidated for m3u-proxy event', [
            'type' => $data['type'] ?? null,
            'id' => $data['id'] ?? null,
            'playlist_uuid' => $data['playlist_uuid'] ?? null,
            'trace_id' => $data['trace_id'] ?? null,
        ]);
    }

    /**
     * Handle provider profile connection tracking based on webhook events
     */
    protected function handleProfileConnectionTracking(string $eventType, string $streamId, array $metadata): void
    {
        $profileId = $metadata['provider_profile_id'] ?? null;

        if (! $profileId) {
            return;
        }

        try {
            $profile = PlaylistProfile::find($profileId);

            if (! $profile) {
                Log::warning('Profile not found for connection tracking', [
                    'profile_id' => $profileId,
                    'stream_id' => $streamId,
                    'event_type' => $eventType,
                ]);

                return;
            }

            // Only clean up on stream_stopped events
            if ($eventType === 'stream_stopped') {
                ProfileService::decrementConnections($profile, $streamId);

                Log::debug('Cleaned up stream tracking via webhook', [
                    'profile_id' => $profileId,
                    'stream_id' => $streamId,
                ]);
            }
        } catch (Exception $e) {
            Log::error('Error handling profile connection tracking', [
                'profile_id' => $profileId,
                'stream_id' => $streamId,
                'event_type' => $eventType,
                'exception_class' => $e::class,
                'exception_code' => $e->getCode(),
            ]);
        }
    }

    /**
     * Handle broadcast callbacks from m3u-proxy.
     *
     * Called when a network broadcast's FFmpeg process exits (either
     * because the programme ended or due to an error).
     *
     * Request format:
     * {
     *   "network_id": "uuid-of-network",
     *   "event": "programme_ended" | "broadcast_failed",
     *   "timestamp": "2024-01-15T12:00:00Z",
     *   "data": {
     *     "exit_code": 0,
     *     "final_segment_number": 520,
     *     "duration_streamed": 3600.5,
     *     "error": "optional error message"
     *   }
     * }
     */
    public function handleBroadcastCallback(Request $request)
    {
        $networkId = $request->input('network_id');
        $event = $request->input('event');
        $data = $request->input('data', []);

        Log::info('Received broadcast callback from proxy', [
            'network_id' => $networkId,
            'event' => $event,
            'status' => $data['status'] ?? null,
            'exit_code' => $data['exit_code'] ?? null,
            'error_type' => $data['error_type'] ?? null,
            'final_segment_number' => $data['final_segment_number'] ?? null,
            'duration_streamed' => $data['duration_streamed'] ?? null,
            'auto_transitioned' => $data['auto_transitioned'] ?? null,
            'trace_id' => $data['trace_id'] ?? $request->header('X-Request-ID'),
        ]);

        if (! $networkId) {
            return response()->json(['error' => 'Missing network_id'], 400);
        }

        // Find network by UUID
        $network = Network::where('uuid', $networkId)->first();

        if (! $network) {
            Log::warning('Broadcast callback for unknown network', ['network_id' => $networkId]);

            return response()->json(['error' => 'Network not found'], 404);
        }

        try {
            $service = app(NetworkBroadcastService::class);

            switch ($event) {
                case 'programme_ended':
                    // Programme completed normally - transition to next
                    $service->handleProgrammeEnded($network, $data);
                    break;

                case 'broadcast_failed':
                    // Broadcast failed - log error and attempt recovery
                    $service->handleBroadcastFailed($network, $data);
                    break;

                default:
                    Log::warning('Unknown broadcast event', [
                        'network_id' => $networkId,
                        'event' => $event,
                    ]);
            }

            return response()->json(['status' => 'ok']);
        } catch (Exception $e) {
            Log::error('Error handling broadcast callback', [
                'network_id' => $networkId,
                'event' => $event,
                'trace_id' => $data['trace_id'] ?? $request->header('X-Request-ID'),
                'exception_class' => $e::class,
                'exception_code' => $e->getCode(),
            ]);

            return response()->json(['error' => 'Failed to handle broadcast callback'], 500);
        }
    }

    /**
     * Append a client_id query parameter to a URL if the request contains one.
     *
     * Each browser tab (and each m3u-tv playback session) supplies a unique client_id
     * so the proxy can maintain a separate stream_clients entry per player, preventing
     * collisions when several players on the same machine watch the same stream, and
     * so the player can later stop exactly its own stream (see stopPlayerStream()).
     * Only IDs in the format the stop endpoints accept are forwarded.
     */
    private function appendClientId(string $url, Request $request): string
    {
        $clientId = $request->input('client_id');

        if (is_string($clientId) && preg_match('/^[\w-]{1,128}$/', $clientId)) {
            $separator = str_contains($url, '?') ? '&' : '?';
            $url .= $separator.'client_id='.rawurlencode($clientId);
        }

        return $url;
    }

    /**
     * Stop a proxy stream initiated by the in-app player.
     *
     * Called via sendBeacon from the browser when a floating/popout player is closed
     * or when the user navigates away. This is a best-effort signal; the proxy will
     * also detect the TCP connection drop independently.
     *
     * Requires an authenticated panel session (see routes/api.php) and verifies the
     * requested channel/episode belongs to that user before touching proxy state, so
     * one user cannot stop another user's stream. Always responds 204 - whether the
     * caller is unauthenticated, the ID is out of scope, or the stop actually
     * happened - so the response can't be used to probe ownership of another ID.
     */
    public function stopPlayerStream(Request $request): Response
    {
        $id = $request->input('id');
        $type = $request->input('type');

        if ((! is_int($id) && ! is_string($id))
            || filter_var($id, FILTER_VALIDATE_INT, ['options' => ['min_range' => 1]]) === false
            || ! $type) {
            return response()->noContent(422);
        }

        $field = match ($type) {
            'channel' => 'channel_id',
            'episode' => 'episode_id',
            default => null,
        };

        if (! $field) {
            return response()->noContent(422);
        }

        // Ownership (and the caller being authenticated at all) is checked here, but
        // deliberately doesn't change the response - always 204 - so it can't be used
        // to probe whether an ID exists or belongs to someone else.
        $user = Auth::user();
        $model = match ($field) {
            'channel_id' => $user ? Channel::find($id) : null,
            'episode_id' => $user ? Episode::find($id) : null,
        };

        if ($model && $user->can('view', $model)) {
            M3uProxyService::stopStreamSafely($field, (string) $id, $request->input('client_id'));
        }

        return response()->noContent();
    }

    /**
     * Media-server source preference: swap a provider VOD movie / episode for
     * its matched media-server item, streamed with its own playlist context.
     * The swap must happen before anything reaches M3uProxyService so no
     * provider connection slot is consumed; the request uuid is dropped
     * because alias/merged-playlist transforms don't apply to the media item.
     *
     * The item the client asked for is recorded on the request first, since the
     * TV app stops its stream by that id (see M3uProxyService::getChannelUrl's
     * requested_channel_id). The timeshift route records its own before swapping
     * to a catchup failover, so an existing value is kept.
     *
     * @return array{0: Channel|Episode, 1: string|null}
     */
    private function preferMediaServerSource(Request $request, Channel|Episode $item, ?string $uuid): array
    {
        $requestedKey = $item instanceof Channel ? 'requested_channel_id' : 'requested_episode_id';
        if (! $request->attributes->has($requestedKey)) {
            $request->attributes->set($requestedKey, $item->id);
        }

        $media = app(MediaSourcePreferenceService::class)->resolveForStreaming($item);

        if ($media === $item) {
            return [$item, $uuid];
        }

        if ($media instanceof Channel) {
            $media->loadMissing(['customPlaylist', 'streamProfile']);
        }

        return [$media, null];
    }
}
