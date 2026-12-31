<?php

namespace App\Http\Controllers\Api;

use App\Http\Controllers\Controller;
use App\Http\Middleware\DispatcharrAuthMiddleware;
use App\Models\Channel;
use App\Models\CustomPlaylist;
use App\Models\MergedPlaylist;
use App\Models\Playlist;
use App\Models\PlaylistAlias;
use App\Services\DispatcharrLoginService;
use App\Services\PlaylistUrlService;
use App\Support\ChannelNumber;
use Dedoc\Scramble\Attributes\Group as ApiGroup;
use Dedoc\Scramble\Attributes\Response as ApiResponse;
use Illuminate\Http\JsonResponse;
use Illuminate\Http\RedirectResponse;
use Illuminate\Http\Request;
use Illuminate\Support\Facades\DB;
use Illuminate\Support\Facades\Redirect;

/**
 * Dispatcharr-compatible API controller.
 *
 * Implements the subset of Dispatcharr API endpoints that emby-xtream
 * expects, using the existing PlaylistAuth credentials for authentication.
 */
#[ApiGroup('Dispatcharr', 'Dispatcharr-compatible endpoints for clients built against Dispatcharr, such as the emby-xtream plugin.', weight: 100)]
class DispatcharrController extends Controller
{
    /**
     * Access token TTL: 1 hour.
     */
    private const ACCESS_TTL = 3600;

    /**
     * Refresh token TTL: 7 days.
     */
    private const REFRESH_TTL = 604800;

    public function __construct(private readonly DispatcharrLoginService $logins) {}

    /**
     * POST /api/accounts/token/
     *
     * Authenticate with PlaylistAuth credentials and return JWT-like tokens.
     */
    public function login(Request $request): JsonResponse
    {
        $request->validate([
            'username' => 'required|string',
            'password' => 'required|string',
        ]);

        $login = $this->logins->authenticate($request->input('username'), $request->input('password'));

        if (! $login) {
            return response()->json(['detail' => 'No active account found with the given credentials'], 401);
        }

        return $this->tokenPair($login);
    }

    /**
     * POST /api/accounts/token/refresh/
     *
     * Refresh an access token using a valid refresh token, while the login it was issued
     * for still works.
     */
    public function refresh(Request $request): JsonResponse
    {
        $request->validate(['refresh' => 'required|string']);

        $payload = DispatcharrAuthMiddleware::verifyToken($request->input('refresh'));

        if (! $payload || ! DispatcharrAuthMiddleware::isRefreshToken($payload) || ($payload['exp'] ?? 0) < time()) {
            return response()->json(['detail' => 'Token is invalid or expired'], 401);
        }

        // Tokens issued before they carried their login need a new login
        $login = $this->logins->fromPayload($payload);

        if (! $login) {
            return response()->json(['detail' => 'Token is invalid or expired'], 401);
        }

        return $this->tokenPair($login);
    }

    /**
     * Issue an access and refresh token for a login.
     *
     * @param  array<int, mixed>  $login
     */
    private function tokenPair(array $login): JsonResponse
    {
        $tokenPayload = [
            ...$this->buildTokenPayload($login[0]),
            'login' => $this->logins->claim($login),
        ];

        return response()->json([
            'access' => DispatcharrAuthMiddleware::createToken($tokenPayload, self::ACCESS_TTL),
            'refresh' => DispatcharrAuthMiddleware::createToken(
                array_merge($tokenPayload, ['type' => 'refresh']),
                self::REFRESH_TTL
            ),
        ]);
    }

    /**
     * GET /api/channels/profiles/
     *
     * Return playlist groups as Dispatcharr-compatible profiles.
     * Each group becomes a profile containing its channel IDs.
     */
    public function profiles(Request $request): JsonResponse
    {
        $playlist = $request->attributes->get('dispatcharr_login')[0];

        $profiles = [];

        // A PlaylistAlias wrapping a CustomPlaylist exposes its own channels()/groupTags()
        // that already delegate to the effective CustomPlaylist (see PlaylistAlias::groups()/
        // groupTags()), so it needs the same tag-based branch below - the Group-model branch
        // it fell through to otherwise calls whereHas('channels') on a Spatie Tag, which has
        // no such relation.
        if ($playlist instanceof CustomPlaylist || ($playlist instanceof PlaylistAlias && $playlist->custom_playlist_id)) {
            // CustomPlaylist groups are Spatie tags, not Group models - they have
            // no channels()/enabled_live_channels() relations, so membership is
            // resolved through the taggables table instead.
            $channelIds = $playlist->channels()
                ->where('channels.enabled', true)
                ->where('channels.is_vod', false)
                ->pluck('channels.id');

            $tags = $playlist->groupTags()
                ->whereIn('id', function ($query) use ($channelIds) {
                    $query->select('tag_id')
                        ->from('taggables')
                        ->where('taggable_type', Channel::class)
                        ->whereIn('taggable_id', $channelIds);
                })
                ->orderBy('order_column')
                ->get();

            foreach ($tags as $tag) {
                $taggedChannelIds = DB::table('taggables')
                    ->where('taggable_type', Channel::class)
                    ->where('tag_id', $tag->id)
                    ->whereIn('taggable_id', $channelIds)
                    ->pluck('taggable_id');

                $profiles[] = [
                    'id' => $tag->id,
                    'name' => $tag->name,
                    'channels' => $taggedChannelIds->values()->all(),
                ];
            }

            return response()->json($profiles);
        }

        // Build one profile per live group with its enabled channel IDs. Not every channel of
        // a source's groups is served through an alias or a merged playlist.
        $served = fn ($query) => $query->whereIn('channels.id', $playlist->channels()->select('channels.id'));
        $groups = $playlist->groups()
            ->whereHas('channels', fn ($q) => $served($q)->where('enabled', true)->where('is_vod', false))
            ->orderBy('sort_order')
            ->with(['enabled_live_channels' => fn ($q) => $served($q)->select(['channels.id', 'channels.group_id'])])
            ->get();

        foreach ($groups as $group) {
            $profiles[] = [
                'id' => $group->id,
                'name' => $group->name,
                'channels' => $group->enabled_live_channels->pluck('id')->values()->all(),
            ];
        }

        return response()->json($profiles);
    }

    /**
     * GET /api/channels/channels/
     *
     * Return channels in Dispatcharr-compatible format with embedded streams and stream_stats.
     * Supports offset-based pagination via `offset` query parameter.
     */
    public function channels(Request $request): JsonResponse
    {
        $login = $request->attributes->get('dispatcharr_login');
        $playlist = $login[0];

        $limit = min((int) $request->input('limit', 2000), 10000);
        $offset = max((int) $request->input('offset', 0), 0);
        $includeStreams = $request->boolean('include_streams', false);

        $channelsQuery = $playlist->channels()
            ->where('channels.enabled', true)
            ->where('channels.is_vod', false)
            ->orderBy('channels.channel')
            ->orderByRaw('COALESCE(channels.channel_minor, 0)');

        $total = $channelsQuery->count();

        $channels = $channelsQuery
            ->offset($offset)
            ->limit($limit)
            ->get();

        $result = [];
        foreach ($channels as $channel) {
            $entry = [
                'id' => $channel->id,
                'uuid' => $this->logins->streamId($login, $channel->id),
                'name' => $channel->name_custom ?? $channel->name,
                // Dispatcharr stores channel numbers as floats, so a sub-channel reports as 5.1
                'channel_number' => $channel->channel
                    ? ($channel->channel_minor ? (float) ChannelNumber::format($channel->channel, $channel->channel_minor) : $channel->channel)
                    : null,
                'tvg_id' => $channel->source_id ?? $channel->stream_id ?? (string) $channel->id,
                'tvc_guide_stationid' => '',
            ];

            if ($includeStreams) {
                $streamStats = $channel->getEmbyStreamStats();

                $entry['streams'] = [
                    [
                        'id' => $channel->id,
                        'name' => $channel->name_custom ?? $channel->name,
                        'stream_id' => is_numeric($channel->source_id)
                            ? (int) $channel->source_id
                            : $channel->id,
                        'stream_stats' => ! empty($streamStats) ? $streamStats : null,
                    ],
                ];
            }

            $result[] = $entry;
        }

        return response()->json($result, 200, [
            'X-Total-Count' => $total,
        ]);
    }

    /**
     * Stream a channel
     *
     * Dispatcharr-compatible stream endpoint used by the emby-xtream plugin. Takes the `uuid`
     * a login got from `/api/channels/channels/` or `/api/vod/movies/{streamId}/`, which plays
     * only while that login works and its playlist has the channel. Streams through m3u-proxy
     * when the playlist has the proxy enabled, or redirects to the stream URL.
     *
     * @response JsonResponse<array{error: 'Channel not found'}, 404>
     *
     * @unauthenticated
     */
    #[ApiResponse(200, 'The stream, when the playlist has the proxy enabled.', mediaType: 'video/mp2t', type: 'string', format: 'binary')]
    #[ApiResponse(302, 'Redirect to the channel stream URL, when the playlist does not use the proxy.', mediaType: 'text/html')]
    public function proxyStream(Request $request, string $uuid): RedirectResponse|JsonResponse
    {
        [$login, $channelId] = $this->logins->resolveStreamId($uuid) ?? [null, null];
        $playlist = $login[0] ?? null;
        $channel = $playlist?->channels()
            ->where('channels.id', $channelId)
            ->where('channels.enabled', true)
            ->first();

        if (! $channel) {
            return response()->json(['error' => 'Channel not found'], 404);
        }

        if ($playlist->enable_proxy) {
            // The login's own, for the proxy's per-login limits and history
            $request->merge(['username' => $login[2], 'playlist_auth_id' => $login[4] ?? null]);

            return app()->call([app(M3uProxyApiController::class), 'channel'], [
                'id' => $channel->id,
                'uuid' => $playlist->uuid,
            ]);
        }

        $streamUrl = PlaylistUrlService::getChannelUrl($channel, $playlist);

        return Redirect::to($streamUrl);
    }

    /**
     * GET /api/vod/movies/{streamId}/
     *
     * Return VOD movie detail (the login's stream id for it) for a given Xtream stream ID.
     */
    public function vodMovieDetail(Request $request, int $streamId): JsonResponse
    {
        $login = $request->attributes->get('dispatcharr_login');

        $channel = $this->resolveVodChannelByStreamId($login[0], $streamId);

        if (! $channel) {
            return response()->json(['detail' => 'Movie not found'], 404);
        }

        return response()->json([
            'id' => $channel->id,
            'uuid' => $this->logins->streamId($login, $channel->id),
        ]);
    }

    /**
     * GET /api/vod/movies/{streamId}/providers/
     *
     * Return provider streams for a VOD movie.
     */
    public function vodMovieProviders(Request $request, int $streamId): JsonResponse
    {
        $playlist = $request->attributes->get('dispatcharr_login')[0];

        $channel = $this->resolveVodChannelByStreamId($playlist, $streamId);

        if (! $channel) {
            return response()->json([], 200);
        }

        return response()->json([
            [
                'id' => $channel->id,
                'stream_id' => is_numeric($channel->source_id)
                    ? (int) $channel->source_id
                    : $channel->id,
                'name' => $channel->name_custom ?? $channel->name,
            ],
        ]);
    }

    /**
     * Resolve a VOD channel by the Xtream stream ID the editor's own
     * get_vod_streams listing emits for it, i.e. its internal id. A separate
     * movie's imported provider `source_id` can collide with that internal
     * id, so checking `id` first and only falling back to `source_id` when
     * no internal match exists keeps the editor's own listing authoritative
     * over the provider-ID compatibility lookup.
     */
    private function resolveVodChannelByStreamId(Playlist|CustomPlaylist|MergedPlaylist|PlaylistAlias $playlist, int $streamId): ?Channel
    {
        $baseQuery = fn () => $playlist->channels()
            ->where('channels.is_vod', true)
            ->where('channels.enabled', true);

        $channel = $baseQuery()->where('channels.id', $streamId)->first();

        return $channel ?? $baseQuery()->where('channels.source_id', (string) $streamId)->first();
    }

    /**
     * Build the token payload from an authenticated playlist.
     *
     * @return array{playlist_id: int, playlist_type: string, user_id: int}
     */
    private function buildTokenPayload(Playlist|CustomPlaylist|MergedPlaylist|PlaylistAlias $playlist): array
    {
        return [
            'playlist_id' => $playlist->id,
            'playlist_type' => get_class($playlist),
            'user_id' => $playlist->user_id,
        ];
    }
}
