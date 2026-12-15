<?php

namespace App\Http\Controllers;

use App\Models\Channel;
use App\Models\CustomPlaylist;
use App\Models\DvrRecording;
use App\Models\Episode;
use App\Models\MediaServerIntegration;
use App\Models\MergedPlaylist;
use App\Models\Playlist;
use App\Models\PlaylistAuth;
use App\Models\PlaylistViewer;
use App\Models\ViewerWatchProgress;
use App\Services\WatchHistory\WatchHistoryScrobbler;
use Illuminate\Http\JsonResponse;
use Illuminate\Http\Request;
use Illuminate\Support\Str;

class WatchProgressController extends Controller
{
    /**
     * Fetch existing watch progress for a stream.
     * Returns null if no progress or viewer can't be resolved.
     */
    public function fetch(Request $request): JsonResponse
    {
        $contentType = $request->input('content_type');

        if ($contentType === 'aiostreams') {
            return $this->fetchAiostreams($request);
        }

        $viewer = $this->resolveViewer($request);
        if (! $viewer) {
            return response()->json(null, 401);
        }

        $streamId = (int) $request->input('stream_id');

        if (! $contentType || ! $streamId) {
            return response()->json(null);
        }

        $progress = ViewerWatchProgress::where('playlist_viewer_id', $viewer->id)
            ->where('content_type', $contentType)
            ->where('stream_id', $streamId)
            ->first(['position_seconds', 'duration_seconds', 'completed', 'watch_count', 'last_watched_at']);

        return response()->json($progress);
    }

    /**
     * Create or update watch progress for a stream.
     *
     * For live: records a tune-in (increments watch_count).
     * For vod/episode: periodically updates position and duration.
     */
    public function update(Request $request): JsonResponse
    {
        $contentType = $request->input('content_type');

        if ($contentType === 'aiostreams') {
            return $this->updateAiostreams($request);
        }

        $viewer = $this->resolveViewer($request);
        if (! $viewer) {
            return response()->json(['error' => 'Unauthenticated'], 401);
        }

        $streamId = (int) $request->input('stream_id');

        if (! $contentType || ! $streamId) {
            return response()->json(['error' => 'content_type and stream_id are required'], 400);
        }

        if ($contentType === 'live') {
            $progress = ViewerWatchProgress::firstOrCreate(
                [
                    'playlist_viewer_id' => $viewer->id,
                    'content_type' => 'live',
                    'stream_id' => $streamId,
                ],
                ['watch_count' => 0, 'last_watched_at' => now()]
            );
            $progress->increment('watch_count');
            $progress->update(['last_watched_at' => now()]);

            return response()->json($progress->only(['watch_count', 'last_watched_at']));
        }

        $positionSeconds = (int) $request->input('position_seconds', 0);
        $durationSeconds = $request->input('duration_seconds') !== null
            ? (int) $request->input('duration_seconds')
            : null;
        $seriesId = $request->input('series_id') ? (int) $request->input('series_id') : null;
        $seasonNumber = $request->input('season_number') ? (int) $request->input('season_number') : null;

        $completed = $request->boolean('completed');
        if (! $completed && $durationSeconds && $durationSeconds > 0) {
            $completed = $positionSeconds >= ($durationSeconds * 0.9);
        }

        // Only set tmdb_id when it resolves - a transient lookup miss should never
        // clobber a previously-recorded value on a later position update for the
        // same stream_id, since that value is what lets us re-link this row if the
        // stream_id itself goes stale later (e.g. a media-server library flush).
        $tmdbId = $this->resolveTmdbId($contentType, $streamId);

        $progress = ViewerWatchProgress::updateOrCreate(
            [
                'playlist_viewer_id' => $viewer->id,
                'content_type' => $contentType,
                'stream_id' => $streamId,
            ],
            [
                'series_id' => $seriesId,
                'season_number' => $seasonNumber,
                ...($tmdbId !== null ? ['tmdb_id' => $tmdbId] : []),
                'position_seconds' => $positionSeconds,
                'duration_seconds' => $durationSeconds,
                'completed' => $completed,
                'last_watched_at' => now(),
            ]
        );

        // Increment watch count once per new play session (fresh record only)
        if ($progress->wasRecentlyCreated) {
            $progress->increment('watch_count');
        }

        app(WatchHistoryScrobbler::class)->queue(
            $progress,
            $viewer->playlist_auth_id,
            WatchHistoryScrobbler::parseClientProviders($request->input('client_scrobblers')),
        );

        return response()->json($progress->only(['position_seconds', 'duration_seconds', 'completed', 'watch_count']));
    }

    /**
     * Fetch watch progress for an AIOStreams item, keyed by aio_item_id (no integer stream_id exists).
     */
    private function fetchAiostreams(Request $request): JsonResponse
    {
        $viewer = $this->resolveAiostreamsViewer($request);
        if (! $viewer) {
            return response()->json(null, 401);
        }

        $aioItemId = $request->input('aio_item_id');
        if (! $aioItemId) {
            return response()->json(null);
        }

        $progress = ViewerWatchProgress::where('playlist_viewer_id', $viewer->id)
            ->where('content_type', 'aiostreams')
            ->where('aio_item_id', $aioItemId)
            ->first(['position_seconds', 'duration_seconds', 'completed', 'watch_count', 'last_watched_at']);

        return response()->json($progress);
    }

    /**
     * Create or update watch progress for an AIOStreams item, keyed by aio_item_id.
     * Also persists the denormalised metadata (title, artwork, plot, etc.) since there's
     * no Channel/Episode row to join against for display elsewhere (e.g. Continue Watching).
     */
    private function updateAiostreams(Request $request): JsonResponse
    {
        $viewer = $this->resolveAiostreamsViewer($request);
        if (! $viewer) {
            return response()->json(['error' => 'Unauthenticated'], 401);
        }

        $aioItemId = $request->input('aio_item_id');
        if (! $aioItemId) {
            return response()->json(['error' => 'aio_item_id is required'], 400);
        }

        $positionSeconds = (int) $request->input('position_seconds', 0);
        $durationSeconds = $request->input('duration_seconds') !== null
            ? (int) $request->input('duration_seconds')
            : null;

        $completed = $request->boolean('completed');
        if (! $completed && $durationSeconds && $durationSeconds > 0) {
            $completed = $positionSeconds >= ($durationSeconds * 0.9);
        }

        $progress = ViewerWatchProgress::updateOrCreate(
            [
                'playlist_viewer_id' => $viewer->id,
                'aio_item_id' => $aioItemId,
            ],
            [
                'content_type' => 'aiostreams',
                'aio_integration_id' => $request->input('aio_integration_id') ? (int) $request->input('aio_integration_id') : null,
                'season_number' => $request->input('season_number') ? (int) $request->input('season_number') : null,
                'episode_number' => $request->input('episode_number') ? (int) $request->input('episode_number') : null,
                'title' => $request->input('title'),
                'episode_title' => $request->input('episode_title'),
                'thumbnail_url' => $request->input('thumbnail_url'),
                'backdrop_url' => $request->input('backdrop_url'),
                'rating' => $request->input('rating'),
                'year' => $request->input('year'),
                'plot' => $request->input('plot'),
                'position_seconds' => $positionSeconds,
                'duration_seconds' => $durationSeconds,
                'completed' => $completed,
                'last_watched_at' => now(),
            ]
        );

        if ($progress->wasRecentlyCreated) {
            $progress->increment('watch_count');
        }

        return response()->json($progress->only(['position_seconds', 'duration_seconds', 'completed', 'watch_count']));
    }

    /**
     * Resolve the current PlaylistViewer from the request, auto-creating if needed.
     *
     * Supports:
     * - Admin users (standard Laravel web auth → admin PlaylistViewer, created on first watch)
     * - Guest panel users (session PlaylistAuth → linked PlaylistViewer, created on first watch)
     */
    private function resolveViewer(Request $request): ?PlaylistViewer
    {
        $contentType = $request->input('content_type');
        $streamId = (int) $request->input('stream_id');
        $playlistId = (int) $request->input('playlist_id');

        $playlist = $playlistId
            ? Playlist::find($playlistId)
            : $this->resolvePlaylistFromContent($contentType, $streamId);

        if (! $playlist) {
            return null;
        }

        return $this->resolveViewerForPlaylist($playlist);
    }

    /**
     * Resolve the current PlaylistViewer for an AIOStreams item.
     * AIOStreams items have no Channel/Episode row to trace back to a playlist, so the
     * anchor Playlist/CustomPlaylist/MergedPlaylist is always re-derived here from the
     * integration itself — mirroring AioStreamsBrowse::resolveViewer() exactly. A raw
     * playlist_id from the client is intentionally ignored: it's ambiguous across the
     * three playlist tables (they don't share an id space), and using it caused
     * progress to be saved against the wrong viewer whenever the integration was
     * attached to a Custom/MergedPlaylist instead of a plain Playlist.
     */
    private function resolveAiostreamsViewer(Request $request): ?PlaylistViewer
    {
        $integrationId = (int) $request->input('aio_integration_id');
        $integration = $integrationId ? MediaServerIntegration::find($integrationId) : null;

        if (! $integration) {
            return null;
        }

        $playlist = null;
        foreach ([Playlist::class, CustomPlaylist::class, MergedPlaylist::class] as $model) {
            $playlist = $model::where('user_id', $integration->user_id)
                ->where('aiostreams_integration_id', $integration->id)
                ->first();
            if ($playlist) {
                break;
            }
        }
        $playlist ??= Playlist::where('user_id', $integration->user_id)->first();

        if (! $playlist) {
            return null;
        }

        return $this->resolveViewerForPlaylist($playlist);
    }

    /**
     * Shared admin/guest-session PlaylistViewer resolution for a known Playlist.
     */
    private function resolveViewerForPlaylist(Playlist|CustomPlaylist|MergedPlaylist $playlist): ?PlaylistViewer
    {
        // Admin panel: standard Laravel auth — find or create the admin viewer,
        // but only for the playlist's owner. Anyone else falls through to the
        // guest-session path, so a logged-in user can't read or overwrite
        // another user's watch progress.
        if (auth()->check() && (int) $playlist->user_id === (int) auth()->id()) {
            $user = auth()->user();

            return PlaylistViewer::firstOrCreate(
                [
                    'viewerable_type' => $playlist->getMorphClass(),
                    'viewerable_id' => $playlist->id,
                    'is_admin' => true,
                ],
                [
                    'ulid' => (string) Str::ulid(),
                    'name' => $user->name,
                ]
            );
        }

        // Guest panel: session-based auth keyed by playlist UUID
        $prefix = base64_encode($playlist->uuid).'_';
        $username = session("{$prefix}guest_auth_username");
        $password = session("{$prefix}guest_auth_password");

        if ($username && $password) {
            $playlistAuth = PlaylistAuth::where('username', $username)
                ->where('password', $password)
                ->first();

            if ($playlistAuth) {
                return PlaylistViewer::firstOrCreate(
                    [
                        'playlist_auth_id' => $playlistAuth->id,
                        'viewerable_type' => $playlist->getMorphClass(),
                        'viewerable_id' => $playlist->id,
                    ],
                    [
                        'ulid' => (string) Str::ulid(),
                        'name' => $playlistAuth->name,
                        'is_admin' => false,
                    ]
                );
            }
        }

        return null;
    }

    /**
     * Resolve the TMDB id for the content currently being recorded, so it can be
     * stored alongside the progress row and used to re-link that row if stream_id
     * ever goes stale (e.g. after a media-server library flush regenerates ids).
     */
    private function resolveTmdbId(string $contentType, int $streamId): ?int
    {
        return match ($contentType) {
            'vod' => Channel::find($streamId)?->getTmdbId(),
            'episode' => Episode::where('id', $streamId)->value('tmdb_id'),
            default => null,
        };
    }

    private function resolvePlaylistFromContent(string $contentType, int $streamId): ?Playlist
    {
        $playlistId = match ($contentType) {
            'episode' => Episode::where('id', $streamId)->value('playlist_id'),
            // Use the recording's own channel's real source playlist rather than the
            // DvrSetting's owner, which may be a Custom/Merged playlist with no single
            // real Playlist id to record progress against.
            'dvr_recording' => DvrRecording::where('id', $streamId)
                ->with('channel.playlist')
                ->first()
                ?->channel
                ?->playlist
                ?->id,
            default => Channel::where('id', $streamId)->value('playlist_id'),
        };

        return $playlistId ? Playlist::find($playlistId) : null;
    }
}
