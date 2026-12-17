<?php

namespace App\Http\Controllers;

use App\Models\Network;
use App\Services\NetworkBroadcastService;
use Symfony\Component\HttpFoundation\StreamedResponse;

/**
 * NetworkPlaylistController - Generate M3U playlist for Networks.
 *
 * Serves a single network as a one-channel M3U. Multi-network output goes through
 * network playlists (Playlist::is_network_playlist), which carry the regular
 * playlist output auth. The old per-user and per-integration shortcuts were keyed
 * by enumerable integer ids with no auth and were removed (GHSA-hfj4-3rvv-295f).
 */
class NetworkPlaylistController extends Controller
{
    /**
     * Generate M3U playlist for a single network.
     *
     * Route: /network/{network}/playlist.m3u
     */
    public function single(Network $network): StreamedResponse
    {
        if (! $network->enabled) {
            abort(404, 'Network is disabled');
        }

        // For on-demand broadcast: trigger startup so the stream is ready when the client connects.
        if ($network->broadcast_enabled && $network->broadcast_requested && $network->broadcast_on_demand && ! $network->isBroadcasting()) {
            $broadcastService = app(NetworkBroadcastService::class);
            $broadcastService->markConnectionSeen($network);
            $broadcastService->startNow($network);
        }

        $baseUrl = url('/');

        // Always return a proper M3U with tvg-id/tvg-logo/x-tvg-url so IPTV clients
        // (Emby, Jellyfin, etc.) can match the channel to EPG data. The stream URL
        // inside the M3U already points to HLS when broadcasting, so playback is
        // unaffected — only the redirect (which stripped all metadata) is removed.
        return response()->stream(function () use ($network, $baseUrl) {
            $epgUrl = $network->epg_url;
            echo "#EXTM3U x-tvg-url=\"{$epgUrl}\"\n";

            $this->outputNetworkChannel($network, $baseUrl);
        }, 200, [
            'Content-Type' => 'audio/x-mpegurl',
            'Content-Disposition' => 'inline; filename="'.$network->name.'.m3u"',
            'Cache-Control' => 'no-cache, no-store, must-revalidate',
        ]);
    }

    /**
     * Output a single network as an M3U channel entry.
     */
    protected function outputNetworkChannel(Network $network, string $baseUrl): void
    {
        $name = $network->name;
        $channelNumber = $network->channel_number ?? $network->id;
        $tvgId = "network-{$network->id}";
        $logo = $network->logo ?: "{$baseUrl}/placeholder.png";
        $group = $network->effective_group_name;
        $streamUrl = $network->stream_url;

        // Build EXTINF line
        $extInf = '#EXTINF:-1';
        $extInf .= " tvg-chno=\"{$channelNumber}\"";
        $extInf .= " tvg-id=\"{$tvgId}\"";
        $extInf .= " tvg-name=\"{$name}\"";
        $extInf .= " tvg-logo=\"{$logo}\"";
        $extInf .= " group-title=\"{$group}\"";
        $extInf .= ",{$name}";

        echo "{$extInf}\n";
        echo "{$streamUrl}\n";
    }
}
