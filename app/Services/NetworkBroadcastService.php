<?php

namespace App\Services;

use App\Enums\TranscodeMode;
use App\Models\MediaServerIntegration;
use App\Models\Network;
use App\Models\NetworkContent;
use App\Models\NetworkProgramme;
use Carbon\Carbon;
use Illuminate\Database\Eloquent\Collection;
use Illuminate\Database\Eloquent\Model;
use Illuminate\Http\Request;
use Illuminate\Support\Facades\Log;

/**
 * NetworkBroadcastService - Manages continuous HLS broadcasting for Networks.
 *
 * This service handles:
 * 1. Starting broadcasts via the m3u-proxy service
 * 2. Monitoring running broadcasts
 * 3. Gracefully stopping broadcasts
 * 4. Building broadcast configuration for the proxy
 *
 * The actual FFmpeg processing is handled by the m3u-proxy service.
 * Laravel handles scheduling, programme transitions, and orchestration.
 */
class NetworkBroadcastService
{
    protected M3uProxyService $proxyService;

    public function __construct()
    {
        $this->proxyService = new M3uProxyService;
    }

    protected function getProxyService(): M3uProxyService
    {
        if (! isset($this->proxyService)) {
            $this->proxyService = new M3uProxyService;
        }

        return $this->proxyService;
    }

    /**
     * Start broadcasting for a network via the proxy.
     *
     * @return bool True if broadcast started successfully
     */
    public function start(Network $network): bool
    {
        return $this->startRequested($network);
    }

    /**
     * Start broadcasting for a requested network.
     *
     * If on-demand mode is enabled and no recent connection has been seen,
     * this method waits for a viewer connection instead of starting immediately.
     */
    public function startRequested(Network $network): bool
    {
        return $this->startInternal($network, false);
    }

    /**
     * Force immediate start regardless of on-demand waiting state.
     */
    public function startNow(Network $network): bool
    {
        return $this->startInternal($network, true);
    }

    /**
     * Mark that a viewer connection was seen for this network.
     */
    public function markConnectionSeen(Network $network): void
    {
        $network->update([
            'broadcast_last_connection_at' => now(),
        ]);
    }

    /**
     * Start broadcasting for a network via the proxy.
     *
     * @param  bool  $forceStart  When true, bypass on-demand waiting behavior.
     * @return bool True if broadcast started successfully
     */
    protected function startInternal(Network $network, bool $forceStart = false): bool
    {
        if (! $network->enabled) {
            Log::warning('Cannot start broadcast: network not enabled', [
                'network_id' => $network->id,
                'network_name' => $network->name,
            ]);

            return false;
        }

        if (! $network->broadcast_enabled) {
            Log::warning('Cannot start broadcast: broadcast not enabled', [
                'network_id' => $network->id,
                'network_name' => $network->name,
            ]);

            return false;
        }

        if (! $forceStart && $network->isWaitingForConnection()) {
            Log::info('Broadcast start deferred - waiting for viewer connection', [
                'network_id' => $network->id,
                'network_name' => $network->name,
            ]);

            return false;
        }

        // Check if scheduled start is enabled and we haven't reached the time yet
        if ($network->broadcast_schedule_enabled && $network->broadcast_scheduled_start) {
            if (now()->lt($network->broadcast_scheduled_start)) {
                Log::info('Cannot start broadcast - waiting for scheduled start time', [
                    'network_id' => $network->id,
                    'scheduled_start' => $network->broadcast_scheduled_start->toIso8601String(),
                    'seconds_remaining' => now()->diffInSeconds($network->broadcast_scheduled_start, false),
                ]);

                return false;
            }
        }

        // Check if already broadcasting via proxy
        if ($this->isProcessRunning($network)) {
            Log::info('Broadcast already running via proxy', [
                'network_id' => $network->id,
                'uuid' => $network->uuid,
            ]);

            return true;
        }

        // Determine programme to broadcast.
        // Priority: current programme > next programme > persisted (only if still valid)
        $programme = $network->getCurrentProgramme();

        if (! $programme) {
            // No current programme - try to get the next upcoming one
            $programme = $network->getNextProgramme();

            if ($programme) {
                Log::info('No current programme, using next upcoming programme', [
                    'network_id' => $network->id,
                    'next_programme_id' => $programme->id,
                    'next_programme_title' => $programme->title,
                    'next_programme_start' => $programme->start_time->toIso8601String(),
                ]);
            }
        }

        // Only fall back to persisted programme if it's STILL AIRING (not ended)
        if (! $programme && $network->broadcast_programme_id) {
            $persistedProgramme = NetworkProgramme::find($network->broadcast_programme_id);
            if ($persistedProgramme && $persistedProgramme->end_time->gt(now())) {
                // Persisted programme is still valid (hasn't ended yet)
                $programme = $persistedProgramme;
                Log::info('Using persisted programme that is still airing', [
                    'network_id' => $network->id,
                    'programme_id' => $programme->id,
                    'programme_title' => $programme->title,
                ]);
            } else {
                // Persisted programme has ended - clear the stale reference
                Log::info('Clearing stale persisted programme reference (programme has ended)', [
                    'network_id' => $network->id,
                    'old_programme_id' => $network->broadcast_programme_id,
                ]);
                $network->update([
                    'broadcast_programme_id' => null,
                    'broadcast_initial_offset_seconds' => null,
                ]);
            }
        }

        if (! $programme) {
            // During the boot grace period, treat missing programme as transient —
            // slow storage may not have loaded schedule data yet.
            if ($network->broadcast_boot_recovery_until && now()->lt($network->broadcast_boot_recovery_until)) {
                Log::warning('No programme found during boot grace period — will retry on next tick', [
                    'network_id' => $network->id,
                    'network_name' => $network->name,
                    'grace_period_until' => $network->broadcast_boot_recovery_until->toIso8601String(),
                ]);

                $network->update(['broadcast_error' => 'Waiting for schedule data (boot recovery)...']);

                return false;
            }

            Log::warning('No current programme to broadcast', [
                'network_id' => $network->id,
            ]);

            $network->update([
                'broadcast_requested' => false,
                'broadcast_error' => 'No programme scheduled to broadcast.',
            ]);

            return false;
        }

        // Compute seek position: if there is a persisted broadcast reference use it, otherwise use current programme seek
        $seekPosition = $network->getPersistedBroadcastSeekForNow() ?? $network->getCurrentSeekPosition();
        $remainingDuration = $network->getCurrentRemainingDuration();

        // If we have a session ID from a previous failed attempt (e.g. during boot
        // recovery retries), reuse it so PlexService calls /decision with the SAME
        // session instead of generating a new random one each time. This prevents
        // orphaned phantom sessions from accumulating on Plex, which would block new
        // transcode requests for the same media item.
        $existingSessionId = $network->broadcast_transcode_session_id;

        // Get stream URL with seek position built-in (media server handles seeking)
        $streamUrl = $this->getStreamUrl($network, $programme, $seekPosition, $existingSessionId);
        if (! $streamUrl) {
            // During the boot grace period, treat a missing stream URL as transient —
            // the media server integration or content data may not be available yet
            // on slow storage.
            if ($network->broadcast_boot_recovery_until && now()->lt($network->broadcast_boot_recovery_until)) {
                Log::warning('Failed to get stream URL during boot grace period — will retry on next tick', [
                    'network_id' => $network->id,
                    'network_name' => $network->name,
                    'grace_period_until' => $network->broadcast_boot_recovery_until->toIso8601String(),
                ]);

                $network->update(['broadcast_error' => 'Waiting for stream URL (boot recovery)...']);

                return false;
            }

            Log::error('Failed to get stream URL', [
                'network_id' => $network->id,
            ]);

            $network->update([
                'broadcast_requested' => false,
                'broadcast_error' => 'Failed to get stream URL from media server.',
            ]);

            return false;
        }

        Log::info("📍 BROADCAST SEEK CALCULATION: {$network->name}", [
            'network_id' => $network->id,
            'programme_id' => $programme->id,
            'programme_title' => $programme->title,
            'programme_start' => $programme->start_time->toIso8601String(),
            'programme_end' => $programme->end_time->toIso8601String(),
            'now' => now()->toIso8601String(),
            'seek_position_seconds' => $seekPosition,
            'seek_position_formatted' => gmdate('H:i:s', $seekPosition),
            'remaining_duration_seconds' => $remainingDuration,
            'remaining_duration_formatted' => gmdate('H:i:s', $remainingDuration),
        ]);

        // Start broadcast via proxy
        $result = $this->startViaProxy($network, $streamUrl, $seekPosition, $remainingDuration, $programme);

        if ($result === true) {
            // Success - clear any previous error, reset retry counters, and clear boot grace period
            $network->update([
                'broadcast_error' => null,
                'broadcast_fail_count' => 0,
                'broadcast_last_exit_code' => null,
                'broadcast_boot_recovery_until' => null,
            ]);
        } elseif ($result === null) {
            // Transient failure (proxy not reachable) - keep broadcast_requested = true
            // so the next tick will retry. Don't clear the request flag.
            Log::info('Broadcast start deferred due to transient proxy failure (will retry)', [
                'network_id' => $network->id,
            ]);
        } else {
            // Permanent failure - clear broadcast_requested so it doesn't stay stuck on "Starting"
            $network->update(['broadcast_requested' => false]);
        }

        return (bool) $result;
    }

    /**
     * Start broadcast via the proxy service.
     */
    protected function startViaProxy(
        Network $network,
        string $streamUrl,
        int $seekPosition,
        int $remainingDuration,
        NetworkProgramme $programme
    ): ?bool {
        $startNumber = max(0, $network->broadcast_segment_sequence ?? 0);
        $addDiscontinuity = $startNumber > 0;

        // Get the callback URL
        $callbackUrl = $this->getProxyService()->getBroadcastCallbackUrl();

        // Seek-coordination rules (verified against a live Emby at 192.168.1.42:18096):
        //  - Static URL (static=true, no VideoCodec=copy): Emby IGNORES StartTimeTicks/offset
        //    server-side (returns identical bytes with or without the flag — verified by md5).
        //    The static endpoint DOES support byte-range requests (Accept-Ranges: bytes,
        //    206 Partial Content), so ffmpeg can seek it via input -ss (byte-range).
        //    ffmpeg must always seek. seek_seconds = $seekPosition.
        //  - Server transcode URL (TranscodeMode::Server): Emby honors StartTimeTicks
        //    server-side (this is what the transcode session was built for). ffmpeg must NOT
        //    also seek. seek_seconds = 0.
        //  - Remux URL (VideoCodec=copy with StartTimeTicks): Emby SILENTLY IGNORES
        //    StartTimeTicks on this endpoint (returns the full file from byte 0 with
        //    Accept-Ranges: none and unknown duration — verified by direct probe). ffmpeg
        //    also can't seek it because the remux has no Range support and no duration.
        //    The naive contract (send seek_seconds = 0 and trust the server) silently plays
        //    from content-time 0 instead of the requested seek offset.
        //
        //    Remediation: when a seek is required on a remux URL, rewrite the URL to the
        //    seek-capable static endpoint by stripping VideoCodec=copy AND StartTimeTicks/offset
        //    (Emby ignores both on static anyway). The static endpoint supports byte-range
        //    requests so ffmpeg can seek it via input -ss. The static endpoint also preserves
        //    all original streams, so the resolved absolute MediaStreams audio index maps
        //    directly to ffmpeg's track position — ffmpeg can -map 0:a:{idx} to honour the
        //    preferred-audio-language selection that originally required the remux.
        //    After the rewrite, the URL is no longer a "remux" and behaves like static:
        //    ffmpeg MUST seek. seek_seconds = $seekPosition.
        $isServerTranscode = ($network->transcode_mode ?? null) === TranscodeMode::Server;
        $urlHasSeeking = preg_match('/[?&](offset|StartTimeTicks)=/', $streamUrl);
        $urlIsRemux = preg_match('/[?&]VideoCodec=copy\b/', $streamUrl);

        // Rewrite a remux+seek URL to the seek-capable static endpoint. Strip
        // VideoCodec=copy (the remux trigger) AND StartTimeTicks/offset (Emby ignores both
        // on static — verified by md5 — so they're just noise after the rewrite).
        // Keep AudioStreamIndex (no-op on static but harmless; ffmpeg does the selection).
        $remuxRewrittenToStatic = false;
        if ($urlIsRemux && $urlHasSeeking) {
            $streamUrl = preg_replace('/[?&]VideoCodec=copy\b/', '', $streamUrl);
            $streamUrl = preg_replace('/[?&](?:offset|StartTimeTicks)=[^&]*/', '', $streamUrl);
            $streamUrl = str_replace('?&', '?', $streamUrl);
            if (str_ends_with($streamUrl, '?')) {
                $streamUrl = rtrim($streamUrl, '?');
            }
            // Add static=true if the URL doesn't already have it (EmbyJellyfinService adds
            // static=true only when there's no audio selection; after the audio selection
            // was the trigger for VideoCodec=copy, static was NOT added, so we add it now).
            if (! str_contains($streamUrl, 'static=')) {
                $separator = str_contains($streamUrl, '?') ? '&' : '?';
                $streamUrl .= $separator.'static=true';
            }
            $urlIsRemux = false;
            // After the rewrite the URL no longer carries server-side seeking; ffmpeg must
            // do the seek itself against the now-seekable static endpoint.
            $urlHasSeeking = false;
            // Mark that the rewrite just fired — only the rewritten-static path is a
            // candidate for the #range= byte-offset hint below.
            $remuxRewrittenToStatic = true;
        }

        // Range hint for the rewritten-static path. Emby's static endpoint supports HTTP
        // byte-range requests but ignores StartTimeTicks server-side. After the rewrite
        // strips the server-side seek, the only way to land ffmpeg at the right byte is
        // a Range header on the very first read. The proxy accepts a `#range=<n>-$`
        // fragment on the stream URL as a one-shot byte offset; ffmpeg then issues the
        // range request and from byte N+ reads normally. Only Emby's rewritten-static URL
        // gets this — non-Emby servers don't honour the static endpoint the same way and
        // the rest of the URL shapes don't need it.
        if ($remuxRewrittenToStatic && $seekPosition > 0) {
            try {
                $integration = $network->mediaServerIntegration;

                if ($integration && $integration->isEmby()) {
                    $itemId = $this->getMediaServerItemId($programme->contentable);

                    if ($itemId) {
                        $sizeMeta = MediaServerService::make($integration)->getStreamByteSize($itemId);

                        if ($sizeMeta && ! empty($sizeMeta['runtime_seconds']) && $sizeMeta['runtime_seconds'] > 0) {
                            $offset = intval(($seekPosition / $sizeMeta['runtime_seconds']) * $sizeMeta['bytes']);
                            Log::debug('📍 #range= byte offset computed for rewritten-static URL', [
                                'network_id' => $network->id,
                                'item_id' => $itemId,
                                'seek_seconds' => $seekPosition,
                                'runtime_seconds' => $sizeMeta['runtime_seconds'],
                                'bytes' => $sizeMeta['bytes'],
                                'offset' => $offset,
                            ]);
                            $streamUrl .= '#range='.$offset.'-';
                        } else {
                            Log::warning('📍 #range= byte offset NOT computed — getStreamByteSize returned unusable data', [
                                'network_id' => $network->id,
                                'item_id' => $itemId,
                                'seek_seconds' => $seekPosition,
                                'size_meta' => $sizeMeta,
                            ]);
                        }
                    }
                }
            } catch (\Exception $e) {
                Log::warning('Failed to compute #range= byte offset for rewritten-static URL', [
                    'network_id' => $network->id,
                    'exception_class' => $e::class,
                    'exception_code' => $e->getCode(),
                ]);
            }
        }

        // Server transcode: Emby honors StartTimeTicks server-side, ffmpeg must NOT seek.
        // Static (raw or post-rewrite): Emby ignores StartTimeTicks server-side; the
        // static endpoint IS seekable (Range support), so ffmpeg MUST seek via input -ss.
        $ffmpegSeekSeconds = ($isServerTranscode && $urlHasSeeking) ? 0 : $seekPosition;

        // If using server-side transcoding, ensure we have a valid transcode start URL from the media server
        if ((($network->transcode_mode ?? null) === TranscodeMode::Server) && empty($streamUrl)) {
            Log::error('Failed to construct transcode start URL for server-side transcoding', [
                'network_id' => $network->id,
                'network_uuid' => $network->uuid,
            ]);

            $network->update([
                'broadcast_error' => 'Failed to obtain transcode start URL from media server.',
            ]);

            return false;
        }

        $subtitleInfo = $this->resolveSubtitleInfo($network, $programme, $seekPosition);

        // When the media server already seeked the subtitle URL server-side (rebasing its
        // cues to zero at $seekPosition, mirroring the video's own StartTimeTicks seek), the
        // subtitle input shares the video's timeline origin and must NOT be seeked again in
        // the proxy — so the proxy seek is 0. Otherwise (full-file subtitle, e.g. a provider
        // that can't seek server-side) the proxy still needs the true offset. This single
        // source of truth replaces the old always-full-offset value that desynced whenever
        // the subtitle was in fact already server-seeked.
        $subtitleSeekSeconds = $subtitleInfo['server_seeked'] ? 0 : $seekPosition;

        $payload = [
            'stream_url' => $streamUrl,
            'seek_seconds' => $ffmpegSeekSeconds,
            'duration_seconds' => $remainingDuration,
            'segment_start_number' => $startNumber,
            'add_discontinuity' => $addDiscontinuity,
            'segment_duration' => $network->segment_duration ?? 6,
            'hls_list_size' => $network->hls_list_size ?? 20,
            // transcode => true tells the proxy to run FFmpeg for this broadcast.
            // Local mode -> proxy should transcode; Server/Direct -> proxy should passthrough
            'transcode' => ($network->transcode_mode ?? null) === TranscodeMode::Local,
            'video_bitrate' => $network->video_bitrate ? (string) $network->video_bitrate : null,
            'audio_bitrate' => $network->audio_bitrate ?? 192,
            'video_resolution' => $network->video_resolution,
            // Additional transcode settings for local mode
            'video_codec' => $network->video_codec,
            'audio_codec' => $network->audio_codec,
            'preset' => $network->transcode_preset,
            'hwaccel' => $network->hwaccel,
            // Preferred audio language (ISO 639 code, e.g. "eng", "jpn") forwarded to the
            // proxy so FFmpeg can select via -map 0:a:m:language:XX?. This replaces the
            // earlier PHP-side index resolution, which required a media-server round-trip
            // and broke on remux URLs. For Server mode the pref is already baked into the
            // stream URL via AudioStreamIndex, so this is null (proxy uses default).
            // Falls back to the network-level default when this specific item has no
            // per-content override (see NetworkContent::preferred_audio_track).
            'preferred_audio_language' => ($network->transcode_mode ?? null) !== TranscodeMode::Server
                ? $this->resolveTrackPreference($network, $programme->contentable, 'preferred_audio_track')
                : null,
            // Whether the proxy should detect embedded subtitle tracks on the source and
            // expose them as a toggleable WebVTT rendition in the HLS output. Only meaningful
            // outside Server mode: Media Server transcoding strips subtitle tracks before the
            // proxy ever receives the stream.
            'subtitles_enabled' => $this->subtitlesEnabledForProxy($network, $programme->contentable),
            // Explicit subtitle URL resolved from the media server's own metadata (covers
            // embedded AND external/sidecar-file subtitles). When present, the proxy uses
            // this directly as a second FFmpeg input instead of probing the raw video stream.
            'subtitle_url' => $subtitleInfo['url'],
            'subtitle_language' => $subtitleInfo['language'],
            // Seek offset the proxy must apply to the subtitle input. It is 0 when the
            // subtitle URL was already seeked server-side (cues rebased to zero at the seek
            // point, matching the video) so the proxy leaves it untouched; otherwise it is
            // the true offset for a full-file subtitle. Derived from $subtitleInfo above.
            'subtitle_seek_seconds' => $subtitleSeekSeconds,
            'callback_url' => $callbackUrl,
            // Pre-compute next programme config for zero-round-trip auto-transition.
            // The proxy will start the next programme immediately when the current
            // FFmpeg exits with code 0, without waiting for a Laravel callback.
            'next_stream_config' => $this->computeNextStreamConfig($network, $programme),
            // Tell the proxy exactly where to write broadcast segments.
            // Honors BROADCAST_TEMP_DIR (default /dev/shm) so ephemeral .ts files
            // are written to RAM and never touch persistent disk.
            'output_dir' => config('proxy.broadcast_temp_dir'),
        ];

        // Attach provider-specific headers for Plex.
        // IMPORTANT: For direct file downloads (TranscodeMode::Direct / Local), Plex returns
        // 503 if X-Plex-Client-Identifier is present — it tries to manage a playback session
        // for the client but has no active session for a raw file request.
        // Only send full Plex session headers when using server-side transcoding.
        try {
            $integration = $network->mediaServerIntegration;
            if ($integration && $integration->isPlex()) {
                $parsed = parse_url($streamUrl);
                parse_str($parsed['query'] ?? '', $qs);

                $isServerTranscode = ($network->transcode_mode ?? null) === TranscodeMode::Server;

                if ($isServerTranscode) {
                    // Server-side transcoding: full Plex session headers required
                    $headers = [
                        'X-Plex-Product' => 'Plex Web',
                        'X-Plex-Client-Identifier' => 'm3u-proxy',
                        'X-Plex-Platform' => 'Chrome',
                        'X-Plex-Device' => 'OSX',
                    ];

                    if (! empty($qs['X-Plex-Token'])) {
                        $headers['X-Plex-Token'] = $qs['X-Plex-Token'];
                    }

                    // Add playback session headers if present
                    if (! empty($qs['session'])) {
                        $headers['X-Plex-Session-Identifier'] = $qs['session'];
                        $headers['X-Plex-Playback-Session-Id'] = $qs['session'];
                    }

                    // Set Accept header based on stream format
                    if (str_contains($streamUrl, 'start.mpd')) {
                        $headers['Accept'] = 'application/dash+xml';
                    } else {
                        $headers['Accept'] = 'application/vnd.apple.mpegurl';
                    }

                    $payload['headers'] = $headers;
                } else {
                    // Direct / Local mode: only send the token header, no session identifiers
                    $headers = [];

                    if (! empty($qs['X-Plex-Token'])) {
                        $headers['X-Plex-Token'] = $qs['X-Plex-Token'];
                    }

                    if (! empty($headers)) {
                        $payload['headers'] = $headers;
                    }
                }
            }
        } catch (\Exception $e) {
            Log::warning('Failed to attach provider-specific headers for broadcast', [
                'network_id' => $network->id,
                'exception_class' => $e::class,
                'exception_code' => $e->getCode(),
            ]);
        }

        Log::info('Starting broadcast via proxy', [
            'network_id' => $network->id,
            'network_uuid' => $network->uuid,
            'programme_id' => $programme->id,
            'seek_seconds' => $seekPosition,
            'duration_seconds' => $remainingDuration,
        ]);

        // Extract the Plex transcode session ID from the stream URL upfront.
        // This is needed on success (to track it), on proxy error (to persist for reuse
        // or clean up), and on exception (to persist for reuse on next retry).
        $transcodeSessionId = $this->extractSessionIdFromUrl($streamUrl);

        try {
            $response = $this->getProxyService()->proxyRequest(
                'POST',
                "/broadcast/{$network->uuid}/start",
                $payload
            );

            if ($response->successful()) {
                $data = $response->json();

                // Update network with broadcast info
                $network->update([
                    'broadcast_started_at' => Carbon::now(),
                    'broadcast_pid' => $data['ffmpeg_pid'] ?? null,
                    'broadcast_programme_id' => $programme->id,
                    'broadcast_initial_offset_seconds' => $seekPosition,
                    'broadcast_transcode_session_id' => $transcodeSessionId,
                ]);

                $logMessage = 'Broadcast started via proxy';
                $logData = [
                    'network_id' => $network->id,
                    'uuid' => $network->uuid,
                    'ffmpeg_pid' => $data['ffmpeg_pid'] ?? null,
                    'status' => $data['status'] ?? 'unknown',
                ];

                // Add recovery message if this was a boot recovery restart
                if ($network->broadcast_boot_recovery_until && now()->lt($network->broadcast_boot_recovery_until)) {
                    $logMessage = 'Broadcast recovered via proxy';
                    $logData['recovery'] = 'boot_recovery';

                    // Also log a prominent recovery message that will show in console
                    Log::info('Broadcast recovery complete', ['network_id' => $network->id]);

                    // Direct console output to ensure it shows up in container logs
                    echo "[RECOVERY] Network {$network->id} is now broadcasting again after container restart\n";
                }

                Log::info($logMessage, $logData);

                Log::info('Broadcast started via proxy', [
                    'network_id' => $network->id,
                    'uuid' => $network->uuid,
                    'ffmpeg_pid' => $data['ffmpeg_pid'] ?? null,
                    'status' => $data['status'] ?? 'unknown',
                ]);

                return true;
            }

            $errorMessage = $response->json('detail') ?? $response->body();
            Log::error('Proxy returned error when starting broadcast', [
                'network_id' => $network->id,
                'status' => $response->status(),
            ]);

            $network->update([
                'broadcast_error' => "Proxy error: {$errorMessage}",
            ]);

            // During boot recovery grace period, treat proxy errors as transient
            // so the tick loop retries instead of permanently giving up.
            // This covers the case where Plex needs a few seconds to release
            // the old transcode session after we cleaned it up in boot recovery.
            if ($network->broadcast_boot_recovery_until && now()->lt($network->broadcast_boot_recovery_until)) {
                // Persist the session ID from this attempt so the NEXT retry reuses it
                // via start() → getStreamUrl(). This prevents accumulating orphaned
                // phantom sessions on Plex — each retry will re-prime the same session
                // instead of creating a new one.
                if ($transcodeSessionId) {
                    $network->update([
                        'broadcast_transcode_session_id' => $transcodeSessionId,
                    ]);
                }

                Log::info('Proxy error during boot grace period — treating as transient (will retry with same session)', [
                    'network_id' => $network->id,
                    'status' => $response->status(),
                    'grace_period_until' => $network->broadcast_boot_recovery_until->toIso8601String(),
                ]);

                return null;
            }

            // Outside of boot recovery: try to stop the orphaned session since we won't retry.
            // Each call to getStreamUrl() for server-side transcode calls the Plex
            // /decision endpoint which registers a new session. If the broadcast start
            // fails, this orphaned session lingers and can cause Plex to return 400
            // Bad Request for subsequent attempts on the same media item.
            $this->stopOrphanedTranscodeSession($network, $transcodeSessionId);

            return false;
        } catch (\Exception $e) {
            // Transient failure (proxy not reachable yet, e.g. during container boot)
            // Return null so the caller knows to retry on the next tick
            Log::warning('Failed to connect to proxy for broadcast (transient, will retry)', [
                'network_id' => $network->id,
                'exception_class' => $e::class,
                'exception_code' => $e->getCode(),
            ]);

            // Persist the session ID so the next retry reuses it instead of creating
            // a new phantom session on Plex via /decision.
            $updateData = ['broadcast_error' => "Failed to connect to proxy: {$e->getMessage()}"];
            if ($transcodeSessionId) {
                $updateData['broadcast_transcode_session_id'] = $transcodeSessionId;
            }
            $network->update($updateData);

            return null;
        }
    }

    /**
     * Stop broadcasting for a network via the proxy.
     */
    public function stop(
        Network $network,
        bool $keepRequested = false,
        bool $preservePlaybackReference = false
    ): bool {
        $resumeOffset = null;
        $resumeProgrammeId = $network->broadcast_programme_id;

        if ($preservePlaybackReference) {
            $resumeOffset = $network->getPersistedBroadcastSeekForNow();

            if ($resumeOffset === null) {
                // No persisted reference — fall back to the live programme position.
                // Resolve getCurrentProgramme() once so we can both warn and compute
                // the offset without issuing two separate queries.
                $currentProgramme = $network->getCurrentProgramme();

                if (! $currentProgramme) {
                    Log::warning('No active programme when preserving broadcast playback reference; seek offset will reset to 0', [
                        'network_id' => $network->id,
                        'network_name' => $network->name,
                        'resume_programme_id' => $resumeProgrammeId,
                    ]);
                }

                $resumeOffset = $currentProgramme
                    ? (int) $currentProgramme->start_time->diffInSeconds(now(), false)
                    : 0;

                if (! $resumeProgrammeId) {
                    $resumeProgrammeId = $currentProgramme?->id;
                }
            } elseif (! $resumeProgrammeId) {
                $resumeProgrammeId = $network->getCurrentProgramme()?->id;
            }
        }

        // Clean up Plex transcode session before stopping
        $this->cleanupTranscodeSession($network);

        // First try to stop via proxy
        try {
            $response = $this->getProxyService()->proxyRequest(
                'POST',
                "/broadcast/{$network->uuid}/stop"
            );

            if ($response->successful()) {
                $data = $response->json();
                $finalSegment = $data['final_segment_number'] ?? 0;

                Log::info('Broadcast stopped via proxy', [
                    'network_id' => $network->id,
                    'uuid' => $network->uuid,
                    'final_segment' => $finalSegment,
                ]);
            }
        } catch (\Exception $e) {
            Log::warning('Failed to stop broadcast via proxy (may already be stopped)', [
                'network_id' => $network->id,
                'exception_class' => $e::class,
                'exception_code' => $e->getCode(),
            ]);
        }

        $stateUpdate = [
            'broadcast_pid' => null,
            'broadcast_requested' => $keepRequested,
            // Reset retry tracking
            'broadcast_fail_count' => 0,
            'broadcast_last_exit_code' => null,
            'broadcast_restart_locked' => false,
            'broadcast_transcode_session_id' => null,
        ];

        if ($preservePlaybackReference && $resumeProgrammeId) {
            $stateUpdate = array_merge($stateUpdate, [
                // Re-anchor the persisted playback reference at stop time so reconnect
                // can resume from the latest timeline position instead of rewinding.
                'broadcast_started_at' => Carbon::now(),
                'broadcast_programme_id' => $resumeProgrammeId,
                'broadcast_initial_offset_seconds' => max(0, (int) $resumeOffset),
            ]);
        } else {
            $stateUpdate = array_merge($stateUpdate, [
                'broadcast_started_at' => null,
                'broadcast_programme_id' => null,
                'broadcast_initial_offset_seconds' => null,
                // Reset sequences on explicit/full stop - next start is fresh
                'broadcast_segment_sequence' => 0,
                'broadcast_discontinuity_sequence' => 0,
            ]);
        }

        // Always update local state
        $network->update($stateUpdate);

        // Clean up via proxy (removes files)
        try {
            $this->getProxyService()->proxyRequest('DELETE', "/broadcast/{$network->uuid}");
        } catch (\Exception $e) {
            Log::warning('Failed to cleanup broadcast files via proxy', [
                'network_id' => $network->id,
                'exception_class' => $e::class,
                'exception_code' => $e->getCode(),
            ]);
        }

        return true;
    }

    /**
     * Check if a network's broadcast is running via the proxy.
     */
    public function isProcessRunning(Network $network): bool
    {
        // Trust local state briefly after startup to avoid false negatives while
        // proxy status catches up (cold starts can report 404 for a few seconds).
        $startupGraceSeconds = max(0, (int) config('proxy.broadcast_on_demand_startup_grace_seconds', 30));
        if ($startupGraceSeconds > 0
            && $network->broadcast_pid
            && $network->broadcast_started_at
            && $network->broadcast_started_at->gte(now()->subSeconds($startupGraceSeconds))) {
            return true;
        }

        try {
            $response = $this->getProxyService()->proxyRequest(
                'GET',
                "/broadcast/{$network->uuid}/status"
            );

            if ($response->successful()) {
                $data = $response->json();

                return in_array($data['status'] ?? '', ['running', 'starting']);
            }

            // 404 means no broadcast running
            if ($response->status() === 404) {
                return false;
            }

            return false;
        } catch (\Exception $e) {
            // Connection error - assume not running
            Log::debug('Could not check broadcast status via proxy', [
                'network_id' => $network->id,
                'exception_class' => $e::class,
                'exception_code' => $e->getCode(),
            ]);

            return false;
        }
    }

    /**
     * Get the stream URL for the current programme content.
     *
     * @param  int  $seekSeconds  Seek position in seconds (0 = start)
     */
    protected function getStreamUrl(Network $network, NetworkProgramme $programme, int $seekSeconds = 0, ?string $sessionId = null): ?string
    {
        $content = $programme->contentable;
        if (! $content) {
            return null;
        }

        // Get media server integration
        $integration = $network->mediaServerIntegration;

        if (! $integration) {
            $integration = $this->getIntegrationFromContent($content);
        }

        if (! $integration) {
            Log::error('No media server integration found', [
                'network_id' => $network->id,
                'programme_id' => $programme->id,
            ]);

            return null;
        }

        // Get item ID
        $itemId = $this->getMediaServerItemId($content);
        if (! $itemId) {
            Log::error('No media server item ID found', [
                'network_id' => $network->id,
                'content_type' => get_class($content),
                'content_id' => $content->id,
            ]);

            return null;
        }

        $service = MediaServerService::make($integration);

        // IMPORTANT: Create a fresh Request object each time. Do NOT use request()
        // (the global singleton) because in the long-running worker process it persists
        // across ticks. Parameters like static=true and StartTimeTicks from a previous
        // broadcast would leak into subsequent calls, causing 400 Bad Request errors
        // when the transcode mode changes.
        $request = new Request;

        // static=true tells media servers to send the raw file without transcoding.
        // Only set it when NOT using server-side transcoding, otherwise it contradicts
        // the transcode parameters and can cause 400 Bad Request errors.
        if (($network->transcode_mode ?? null) !== TranscodeMode::Server) {
            $request->merge(['static' => 'true']); // static stream for HLS
        }

        // For Server transcode mode the media server honors AudioStreamIndex /
        // SubtitleStreamIndex URL params, so we forward the preferences and let
        // PlexService/EmbyJellyfinService resolve them to concrete indexes.
        // For Local/Direct mode the proxy handles selection natively via FFmpeg's
        // -map 0:a:m:language:XX? filter, so we skip the media-server round-trip.
        if (($network->transcode_mode ?? null) === TranscodeMode::Server) {
            $preferredAudioTrack = $this->resolveTrackPreference($network, $content, 'preferred_audio_track');
            $preferredSubtitleTrack = $this->resolveTrackPreference($network, $content, 'preferred_subtitle_track');

            // NOTE: not empty($x) — a resolved track preference can legitimately be
            // the string "0" (the first stream of that type), and PHP's empty("0")
            // is true. That silently dropped the preference whenever the operator's
            // pick happened to be the first audio/subtitle track — very much not a
            // rare case.
            if ($preferredAudioTrack !== null && $preferredAudioTrack !== '') {
                $request->merge(['PreferredAudioTrack' => $preferredAudioTrack]);
            }

            if ($preferredSubtitleTrack !== null && $preferredSubtitleTrack !== '') {
                $request->merge(['PreferredSubtitleTrack' => $preferredSubtitleTrack]);
            }
        }

        // Use media server's native seeking if we need to seek
        if ($seekSeconds > 0) {
            // Jellyfin/Emby use ticks (100-nanosecond intervals)
            $startTimeTicks = $seekSeconds * 10_000_000;
            $request->merge(['StartTimeTicks' => $startTimeTicks]);

            Log::debug('📍 Media server seek applied', [
                'network_id' => $network->id,
                'item_id' => $itemId,
                'seek_seconds' => $seekSeconds,
                'seek_ticks' => $startTimeTicks,
            ]);
        }

        // If using server-side transcoding, attach transcode options to the request
        $transcodeOptions = [];
        if (($network->transcode_mode ?? null) === TranscodeMode::Server) {
            if ($network->video_bitrate) {
                $transcodeOptions['video_bitrate'] = (int) $network->video_bitrate;
            }
            if ($network->audio_bitrate) {
                $transcodeOptions['audio_bitrate'] = (int) $network->audio_bitrate;
            }
            if ($network->video_resolution) {
                $parts = explode('x', $network->video_resolution);
                $w = $parts[0] ?? null;
                $h = $parts[1] ?? null;

                if ($w) {
                    $transcodeOptions['max_width'] = (int) $w;
                }
                if ($h) {
                    $transcodeOptions['max_height'] = (int) $h;
                }
            }

            // Forward codec and preset hints so the media server can honour them
            if (! empty($network->video_codec)) {
                $transcodeOptions['video_codec'] = $network->video_codec;
            }
            if (! empty($network->audio_codec)) {
                $transcodeOptions['audio_codec'] = $network->audio_codec;
            }
            if (! empty($network->transcode_preset)) {
                $transcodeOptions['preset'] = $network->transcode_preset;
            }
        }

        // Forward the session ID so PlexService can reuse it instead of generating
        // a new random one. This prevents orphaned phantom sessions from accumulating
        // on Plex when retrying after a failed start.
        if ($sessionId !== null) {
            $transcodeOptions['session_id'] = $sessionId;
        }

        // For broadcasts, skip Plex's transcode endpoint and use direct file access.
        // This avoids Plex's remuxing overhead which can cause segment 404 errors
        // when Plex can't keep up with real-time demands. FFmpeg will handle all
        // transcoding locally instead (much more reliable for live broadcasting).
        $transcodeOptions['skip_plex_transcode'] = true;

        // Inject the preferred audio track preference into the request so the media
        // server's own track-prefs logic (Plex resolvePreferredStreamId / Emby
        // resolvePreferredStreamIndex) picks the right stream when it builds the
        // direct URL — only for Server transcode mode (see the conditional above).
        // For Local/Direct mode, the raw language string is forwarded to the proxy
        // via startViaProxy() / computeNextStreamConfig() and FFmpeg handles
        // selection with -map 0:a:m:language:XX?, avoiding this round-trip entirely.
        $streamUrl = $service->getDirectStreamUrl($request, $itemId, 'ts', $transcodeOptions);

        return $streamUrl;
    }

    /**
     * Get the media server item ID from content.
     */
    public function getMediaServerItemId($content): ?string
    {
        // First priority: Check info array for media server ID
        // This is the most reliable for media server content
        if (isset($content->info['media_server_id'])) {
            return (string) $content->info['media_server_id'];
        }

        // Check for source_episode_id (for Episodes from Xtream providers)
        if (isset($content->source_episode_id) && $content->source_episode_id) {
            return (string) $content->source_episode_id;
        }

        // Check for source_channel_id (for Channels/VOD from Xtream providers)
        if (isset($content->source_channel_id) && $content->source_channel_id) {
            return (string) $content->source_channel_id;
        }

        // For channels that might store it differently (VOD movie data)
        if (isset($content->movie_data['movie_data']['id'])) {
            return (string) $content->movie_data['movie_data']['id'];
        }

        return null;
    }

    /**
     * Get media server integration from content.
     */
    public function getIntegrationFromContent($content): ?MediaServerIntegration
    {
        // Try to extract from cover URL
        $coverUrl = $content->info['cover_big'] ?? $content->info['movie_image'] ?? null;
        if ($coverUrl && preg_match('#/media-server/(\d+)/#', $coverUrl, $matches)) {
            return MediaServerIntegration::find((int) $matches[1]);
        }

        // Try playlist's integration
        if (isset($content->playlist_id) && $content->playlist) {
            if ($content->playlist->media_server_integration_id) {
                return MediaServerIntegration::find($content->playlist->media_server_integration_id);
            }
        }

        return null;
    }

    /**
     * Handle programme ended callback - transition to next programme.
     *
     * When the proxy includes `auto_transitioned=true` it has already started the
     * next FFmpeg process (zero-round-trip transition). In that case we update DB
     * state atomically to reflect the new running programme without calling start()
     * again. For the normal path we set `broadcast_restart_locked` to prevent the
     * tick loop from racing while start() is in flight.
     */
    public function handleProgrammeEnded(Network $network, array $data): void
    {
        $finalSegment = $data['final_segment_number'] ?? 0;
        $durationStreamed = $data['duration_streamed'] ?? 0;
        $autoTransitioned = $data['auto_transitioned'] ?? false;
        $newPid = $data['new_pid'] ?? null;

        Log::info('Programme completed via proxy', [
            'network_id' => $network->id,
            'final_segment' => $finalSegment,
            'duration_streamed' => $durationStreamed,
            'auto_transitioned' => $autoTransitioned,
        ]);

        // Clean up Plex transcode session before transitioning to next programme
        $this->cleanupTranscodeSession($network);

        if ($autoTransitioned && $newPid !== null) {
            // The proxy already started the next programme — update DB state atomically
            // to reflect the running broadcast without an intermediate null state that
            // the tick loop could misread as "stopped".
            $endedProgrammeId = $network->broadcast_programme_id;
            $network->refresh();

            // Guard: getCurrentProgramme() uses end_time > now(), so a callback that
            // arrives before the wall clock crosses end_time returns the just-ended
            // programme. Skip it so we always resolve the next one.
            $nextProgramme = $network->getCurrentProgramme();
            if ($nextProgramme?->id === $endedProgrammeId) {
                $nextProgramme = null;
            }
            $nextProgramme ??= $network->getNextProgramme();

            $network->update([
                'broadcast_segment_sequence' => $finalSegment + 1,
                'broadcast_started_at' => now(),
                'broadcast_pid' => $newPid,
                'broadcast_programme_id' => $nextProgramme?->id,
                'broadcast_initial_offset_seconds' => 0,
                'broadcast_error' => null,
                'broadcast_fail_count' => 0,
                'broadcast_last_exit_code' => null,
                'broadcast_transcode_session_id' => null,
                'broadcast_restart_locked' => false,
            ]);

            $network->increment('broadcast_discontinuity_sequence');

            Log::info('Auto-transitioned to next programme', [
                'network_id' => $network->id,
                'new_pid' => $newPid,
                'next_programme_id' => $nextProgramme?->id,
            ]);

            return;
        }

        // Normal transition: clear current programme state and start next.
        // Set restart lock to prevent tick loop from also trying to start while
        // this handler's start() call is in flight.
        $network->update([
            'broadcast_segment_sequence' => $finalSegment + 1,
            'broadcast_started_at' => null,
            'broadcast_pid' => null,
            'broadcast_programme_id' => null,
            'broadcast_initial_offset_seconds' => null,
            'broadcast_error' => null,
            'broadcast_fail_count' => 0,
            'broadcast_last_exit_code' => null,
            'broadcast_transcode_session_id' => null,
            'broadcast_restart_locked' => true,
        ]);

        // Increment discontinuity sequence for transition
        $network->increment('broadcast_discontinuity_sequence');

        $network->refresh();
        $nextProgramme = $network->getCurrentProgramme() ?? $network->getNextProgramme();

        try {
            if ($nextProgramme && $network->broadcast_requested) {
                Log::info('Starting next programme via proxy', [
                    'network_id' => $network->id,
                    'programme_id' => $nextProgramme->id,
                ]);

                $this->start($network);
            } else {
                Log::info('No next programme to broadcast', [
                    'network_id' => $network->id,
                    'broadcast_requested' => $network->broadcast_requested,
                ]);
            }
        } finally {
            $network->update(['broadcast_restart_locked' => false]);
        }
    }

    /**
     * Handle broadcast failed callback - attempt recovery with exit code awareness.
     *
     * Fatal exit codes (no retry):
     *   127 = command not found (ffmpeg binary missing)
     *   126 = permission denied on binary
     *   125 = command itself fails (e.g. bad container setup)
     *
     * Transient exit codes (retry with backoff):
     *   8  = generic FFmpeg error (often stream negotiation failure)
     *   1  = generic error
     *   69 = service unavailable
     *   -1 = unknown / not reported
     *
     * Max retries: 5 with exponential backoff (10s, 20s, 40s, 80s, 120s).
     * For 5XX server errors: longer base (15s, 30s, 60s, 120s, 120s).
     */
    public function handleBroadcastFailed(Network $network, array $data): void
    {
        $error = $data['error'] ?? 'Unknown error';
        $exitCode = $data['exit_code'] ?? -1;
        $finalSegment = $data['final_segment_number'] ?? 0;
        $errorType = $data['error_type'] ?? null;

        // The proxy sends TWO callbacks per FFmpeg failure:
        // 1. Primary: contains exit_code and final_segment_number (the real FFmpeg exit)
        // 2. Detail: contains error_type="input_error" (supplementary error context)
        // Only the primary callback should drive retry logic and increment fail_count.
        // The detail callback is logged for observability but otherwise ignored.
        $isDetailCallback = $errorType === 'input_error';

        $isFatal = in_array($exitCode, [125, 126, 127], true);
        $isBootRecovery = $network->broadcast_boot_recovery_until && now()->lt($network->broadcast_boot_recovery_until);

        Log::warning('Broadcast failed via proxy', [
            'network_id' => $network->id,
            'exit_code' => $exitCode,
            'fatal' => $isFatal,
            'final_segment' => $finalSegment,
            'boot_recovery' => $isBootRecovery,
            'detail_only' => $isDetailCallback,
        ]);

        // Detail callbacks (error_type=input_error) are supplementary context from the
        // proxy — e.g. "Server returned 400 Bad Request". They arrive alongside the
        // primary callback that has the real exit_code. Only update the error message
        // for observability; do not modify fail_count or trigger retry logic.
        if ($isDetailCallback) {
            $network->update([
                'broadcast_error' => $error,
            ]);

            return;
        }

        // During boot recovery, the tick loop is the sole retry mechanism. The callback
        // handler must NOT increment fail_count or modify retry state because the tick
        // loop retries unconditionally every tick during the grace period.
        // We only update the error message for observability, preserving all other state.
        if ($isBootRecovery) {
            $network->update([
                'broadcast_error' => $error,
                'broadcast_last_exit_code' => $exitCode,
            ]);

            Log::info('Boot recovery: skipping callback state changes — tick loop handles retries', [
                'network_id' => $network->id,
                'exit_code' => $exitCode,
                'grace_period_until' => $network->broadcast_boot_recovery_until->toIso8601String(),
            ]);

            return;
        }

        $failCount = ($network->broadcast_fail_count ?? 0) + 1;
        $maxRetries = 5;

        // Clean up Plex transcode session (the old session is dead, free the slot)
        $this->cleanupTranscodeSession($network);

        // Update network state with error and retry tracking
        $network->update([
            'broadcast_segment_sequence' => max($finalSegment, $network->broadcast_segment_sequence ?? 0),
            'broadcast_started_at' => null,
            'broadcast_pid' => null,
            'broadcast_error' => $error,
            'broadcast_fail_count' => $failCount,
            'broadcast_last_failed_at' => now(),
            'broadcast_last_exit_code' => $exitCode,
            'broadcast_transcode_session_id' => null,
        ]);

        // Add explanatory text for common scenarios
        $integration = $network->mediaServerIntegration;
        if ($integration instanceof MediaServerIntegration && $integration->isPlex() && $exitCode === 8) {
            // Check if this might be a recent boot recovery issue
            $recentBootRecovery = $network->broadcast_boot_recovery_until &&
                $network->broadcast_boot_recovery_until->diffInMinutes(now()) < 10;

            if ($recentBootRecovery) {
                $additionalInfo = ' — If the container just rebooted, Plex may still be releasing the previous transcode session. This is normal and will be retried automatically.';
            } else {
                $additionalInfo = ' — Plex returned 400 Bad Request, likely due to an orphaned transcode session. Will retry with backoff.';
            }

            // Update error message with additional context
            $network->update([
                'broadcast_error' => $error.$additionalInfo,
            ]);
        }

        // Fatal exit code — stop retrying entirely
        if ($isFatal) {
            Log::error('Broadcast failed with fatal exit code — stopping retries', [
                'network_id' => $network->id,
                'exit_code' => $exitCode,
            ]);

            $network->update([
                'broadcast_requested' => false,
                'broadcast_error' => "Fatal error (exit code {$exitCode}): {$error}. Retries disabled — check your m3u-proxy container.",
            ]);

            return;
        }

        // Max retries exceeded — stop retrying
        if ($failCount >= $maxRetries) {
            Log::error('Broadcast exceeded max retries — stopping', [
                'network_id' => $network->id,
                'fail_count' => $failCount,
                'max_retries' => $maxRetries,
                'last_exit_code' => $exitCode,
            ]);

            // Build error message with context
            $errorMessage = "Failed after {$failCount} retries (last exit code {$exitCode}): {$error}";

            // Add explanatory text for common scenarios
            $integration = $network->mediaServerIntegration;
            if ($integration instanceof MediaServerIntegration && $integration->isPlex() && $exitCode === 8) {
                // Check if this might be a recent boot recovery issue
                $recentBootRecovery = $network->broadcast_boot_recovery_until &&
                    $network->broadcast_boot_recovery_until->diffInMinutes(now()) < 10;

                if ($recentBootRecovery) {
                    $errorMessage .= ' — If the container just rebooted, Plex may still be releasing the previous transcode session. This is normal and should resolve in 2-3 minutes.';
                } else {
                    $errorMessage .= ' — Plex returned 400 Bad Request, likely due to an orphaned transcode session. Try stopping and restarting the broadcast.';
                }
            }

            $network->update([
                'broadcast_requested' => false,
                'broadcast_error' => $errorMessage,
            ]);

            return;
        }

        // Transient failure — retry with exponential backoff.
        // The proxy has already burned through its own 3 rapid retries before
        // calling this callback, so we start with a longer base delay to give
        // the media server time to recover (especially for 5XX errors).
        $network->refresh();
        $currentProgramme = $network->getCurrentProgramme();

        if ($currentProgramme && $network->broadcast_requested) {

            // Acquire restart lock to prevent tick loop from also restarting
            $network->update(['broadcast_restart_locked' => true]);

            // Use a higher base for server errors (5XX) since the server is struggling
            $isServerError = str_contains($error, '5XX') || str_contains($error, 'Server Error');
            $baseDelay = $isServerError ? 15 : 10;
            $backoffSeconds = min($baseDelay * (int) pow(2, $failCount - 1), 120);

            Log::info('Attempting broadcast recovery via proxy with backoff', [
                'network_id' => $network->id,
                'programme_id' => $currentProgramme->id,
                'fail_count' => $failCount,
                'backoff_seconds' => $backoffSeconds,
            ]);

            sleep($backoffSeconds);

            try {
                $this->start($network);
            } finally {
                // Always release the lock
                $network->update(['broadcast_restart_locked' => false]);
            }
        }
    }

    /**
     * Clean up an active Plex transcode session for a network.
     *
     * This calls the Plex `/video/:/transcode/universal/stop` endpoint to
     * release the server-side transcode slot. Without this, orphaned sessions
     * linger and cause 400 Bad Request when starting a new session.
     */
    public function cleanupTranscodeSession(Network $network): void
    {
        $sessionId = $network->broadcast_transcode_session_id;
        if (empty($sessionId)) {
            return;
        }

        $integration = $network->mediaServerIntegration;
        if (! $integration || ! $integration->isPlex()) {
            return;
        }

        try {
            $plexService = new PlexService($integration);
            $stopped = $plexService->stopTranscodeSession($sessionId);

            // After stopping, verify the session is actually released before proceeding.
            // Plex can acknowledge the stop but take several seconds to fully release
            // the session internally, causing 400 Bad Request on the next start attempt.
            if ($stopped && ! app()->runningUnitTests()) {
                $plexService->waitForTranscodeSessionRelease($sessionId, maxAttempts: 6, intervalSeconds: 2);
            }
        } catch (\Exception $e) {
            Log::warning('Failed to stop Plex transcode session during cleanup', [
                'network_id' => $network->id,
                'exception_class' => $e::class,
                'exception_code' => $e->getCode(),
            ]);
        }
    }

    /**
     * Extract the Plex transcode session ID from a stream URL.
     *
     * For server-side transcoding, the stream URL contains a `session` query
     * parameter that was generated by getDirectStreamUrl() when it called the
     * Plex /decision endpoint. This ID is needed to track and clean up the
     * server-side transcode session.
     */
    protected function extractSessionIdFromUrl(string $streamUrl): ?string
    {
        $parsed = parse_url($streamUrl);
        parse_str($parsed['query'] ?? '', $qs);

        return ! empty($qs['session']) ? $qs['session'] : null;
    }

    /**
     * Stop an orphaned Plex transcode session that was primed but never used.
     *
     * When getStreamUrl() is called for server-side transcoding, it calls the
     * Plex /decision endpoint which registers a new transcode session. If the
     * subsequent broadcast start fails, this session lingers on Plex and can
     * cause 400 Bad Request for future attempts on the same media item.
     * This method fires a stop request to release it immediately.
     */
    protected function stopOrphanedTranscodeSession(Network $network, ?string $sessionId): void
    {
        if (empty($sessionId)) {
            return;
        }

        $integration = $network->mediaServerIntegration;
        if (! $integration || ! $integration->isPlex()) {
            return;
        }

        try {
            $plexService = new PlexService($integration);
            $stopped = $plexService->stopTranscodeSession($sessionId);

            if ($stopped) {
                Log::info('Stopped orphaned Plex transcode session after failed start', [
                    'network_id' => $network->id,
                ]);
            }
        } catch (\Exception $e) {
            Log::debug('Could not stop orphaned Plex transcode session (may not exist)', [
                'network_id' => $network->id,
                'exception_class' => $e::class,
                'exception_code' => $e->getCode(),
            ]);
        }
    }

    /**
     * Get status information for a network's broadcast.
     */
    public function getStatus(Network $network): array
    {
        $isRunning = $this->isProcessRunning($network);

        $status = [
            'enabled' => $network->broadcast_enabled,
            'running' => $isRunning,
            'waiting_for_connection' => $network->isWaitingForConnection(),
            'pid' => $network->broadcast_pid,
            'started_at' => $network->broadcast_started_at?->toIso8601String(),
            'hls_url' => $this->getProxyService()->getProxyBroadcastHlsUrl($network),
        ];

        if ($isRunning) {
            $programme = $network->getCurrentProgramme();
            if ($programme) {
                $status['current_programme'] = [
                    'title' => $programme->title,
                    'start_time' => $programme->start_time->toIso8601String(),
                    'end_time' => $programme->end_time->toIso8601String(),
                    'elapsed_seconds' => $programme->getCurrentOffsetSeconds(),
                    'remaining_seconds' => $network->getCurrentRemainingDuration(),
                ];
            }
        }

        return $status;
    }

    /**
     * Check if a network's broadcast needs to be restarted.
     * This is called by the worker loop to determine if we need to switch content.
     */
    public function needsRestart(Network $network): bool
    {
        // Not enabled - no restart needed
        if (! $network->broadcast_enabled) {
            return false;
        }

        // Process died - needs restart if there's content to play
        if (! $this->isProcessRunning($network) && $network->broadcast_requested) {
            return $network->getCurrentProgramme() !== null;
        }

        return false;
    }

    /**
     * Restart the broadcast (stop if running, then start).
     * Used for content transitions.
     */
    public function restart(Network $network): bool
    {
        // Stop any existing broadcast
        $this->stop($network);
        $network->refresh();

        // Start fresh
        return $this->startRequested($network);
    }

    /**
     * Run a single tick of the broadcast worker for a network.
     * This should be called periodically by the worker command.
     *
     * Note: With proxy mode, programme transitions are handled by callbacks
     * from the proxy when FFmpeg exits. The tick is mainly for monitoring
     * and handling cases where callbacks might be missed.
     *
     * @return array Status info about what happened
     */
    public function tick(Network $network): array
    {
        $result = [
            'network_id' => $network->id,
            'action' => 'none',
            'success' => true,
        ];

        // Refresh network state
        $network->refresh();

        // Not enabled - ensure stopped
        if (! $network->broadcast_enabled) {
            if ($network->broadcast_requested) {
                $this->stop($network);
                $result['action'] = 'stopped';
            }

            return $result;
        }

        // Check if scheduled start time is enabled and we haven't reached it yet
        if ($network->broadcast_schedule_enabled && $network->broadcast_scheduled_start) {
            if (now()->lt($network->broadcast_scheduled_start)) {
                if ($network->broadcast_requested && $this->isProcessRunning($network)) {
                    $this->stop($network);
                    $result['action'] = 'stopped_waiting_for_schedule';
                } else {
                    $result['action'] = 'waiting_for_scheduled_start';
                    $result['scheduled_start'] = $network->broadcast_scheduled_start->toIso8601String();
                    $result['seconds_until_start'] = now()->diffInSeconds($network->broadcast_scheduled_start, false);
                }

                return $result;
            }
        }

        // Optimization: Skip proxy status check for networks that aren't supposed to be broadcasting
        // and don't have any lingering state that suggests they might be running
        if (! $network->broadcast_requested && ! $network->broadcast_pid && ! $network->broadcast_started_at) {
            $result['action'] = 'idle';

            return $result;
        }

        // Check if broadcast is running via proxy
        $isRunning = $this->isProcessRunning($network);

        // Get current or next programme
        $programme = $network->getCurrentProgramme();

        if (! $programme) {
            $programme = $network->getNextProgramme();
        }

        // No current or next programme - stop if running
        if (! $programme) {
            if ($isRunning || $network->broadcast_requested) {
                $this->stop($network);
                $result['action'] = 'stopped_no_content';
            } else {
                $result['action'] = 'no_content';
            }

            return $result;
        }

        // Should be running but isn't - start it (only if user requested it)
        if (! $isRunning && $network->broadcast_requested) {
            // Skip if a callback handler is already restarting this broadcast
            if ($network->broadcast_restart_locked) {
                $result['action'] = 'restart_locked';

                return $result;
            }

            if ($network->isWaitingForConnection()) {
                $result['action'] = 'waiting_for_connection';

                return $result;
            }

            Log::info('🔄 BROADCAST RECOVERY: Restarting broadcast via proxy', [
                'network_id' => $network->id,
                'programme_id' => $programme->id,
            ]);

            $success = $this->startRequested($network);
            $result['action'] = 'started';
            $result['success'] = $success;
            $result['programme'] = $programme->title;

            // Direct console output for recovery success
            if ($success && ! app()->runningUnitTests()) {
                echo "[TICK RECOVERY] Network {$network->id} broadcast restarted successfully\n";
            }

            return $result;
        }

        // broadcast_requested is false and not running - just report idle
        if (! $isRunning) {
            $result['action'] = 'idle';

            return $result;
        }

        $startupGraceSeconds = max(0, (int) config('proxy.broadcast_on_demand_startup_grace_seconds', 30));
        $inStartupGrace = $startupGraceSeconds > 0
            && $network->broadcast_started_at
            && $network->broadcast_started_at->gte(now()->subSeconds($startupGraceSeconds));

        if ($network->isOnDemandBroadcast() && ! $inStartupGrace && ! $network->hasRecentBroadcastConnection($network->getBroadcastConnectionWindowSeconds())) {
            $this->stop($network, keepRequested: true, preservePlaybackReference: true);
            $result['action'] = 'stopped_waiting_for_connection';

            return $result;
        }

        // Running normally - report monitoring status
        $remaining = $network->getCurrentRemainingDuration();
        $result['action'] = 'monitoring';
        $result['remaining_seconds'] = $remaining;

        return $result;
    }

    /**
     * Get all networks that should be broadcasting.
     *
     * @return Collection
     */
    public function getBroadcastingNetworks()
    {
        return Network::where('broadcast_enabled', true)
            ->where('enabled', true)
            ->get();
    }

    /**
     * Perform boot recovery for broadcast networks.
     *
     * After an unclean container shutdown, broadcast_requested may have been cleared
     * by a transient proxy failure, or stale process state (pid, started_at) may
     * linger. This method resets that state so the tick loop can restart broadcasts.
     *
     * A boot grace period (broadcast_boot_recovery_until) is stamped so that
     * transient failures during slow-storage startup — such as missing programme
     * data or stream URL lookups — are retried rather than permanently giving up.
     *
     * Call this ONCE before the continuous worker loop (not for --once mode).
     *
     * @param  Network|null  $network  If provided, recover only this network. Otherwise recover all broadcasting networks.
     * @return int Number of networks recovered
     */
    public function performBootRecovery(?Network $network = null): int
    {
        if ($network) {
            $networks = collect([$network])->filter(fn (Network $n) => $n->broadcast_enabled && $n->enabled);
        } else {
            $networks = $this->getBroadcastingNetworks();
        }

        $recovered = 0;
        $gracePeriodUntil = now()->addMinutes(4);

        // Wait briefly for the proxy to become available after boot.
        // Cleanup calls below need the proxy, so give it a few seconds to start.
        $this->waitForProxy(maxAttempts: 6, intervalSeconds: 5);

        foreach ($networks as $net) {
            // 1. Clean up orphaned Plex transcode sessions BEFORE clearing the session ID.
            //    Without this, Plex may refuse new /decision requests (400 Bad Request)
            //    because the old transcode session is still active server-side.
            if ($net->broadcast_transcode_session_id) {
                $this->cleanupTranscodeSession($net);
            }

            // 2. Stop any lingering FFmpeg processes in the proxy for this network.
            //    After a hard reboot this is unlikely to find anything, but is defensive.
            try {
                $this->getProxyService()->proxyRequest(
                    'POST',
                    "/broadcast/{$net->uuid}/stop"
                );
            } catch (\Exception $e) {
                Log::debug('BOOT RECOVERY: Could not stop broadcast via proxy (expected if not running)', [
                    'network_id' => $net->id,
                    'exception_class' => $e::class,
                    'exception_code' => $e->getCode(),
                ]);
            }

            // 3. Delete stale segment files from disk via the proxy.
            //    Without this, old .ts files and manifests accumulate across reboots.
            try {
                $this->getProxyService()->proxyRequest('DELETE', "/broadcast/{$net->uuid}");
            } catch (\Exception $e) {
                Log::debug('BOOT RECOVERY: Could not cleanup broadcast files via proxy', [
                    'network_id' => $net->id,
                    'exception_class' => $e::class,
                    'exception_code' => $e->getCode(),
                ]);
            }

            // 4. Reset DB state so the tick loop will attempt a fresh start.
            $net->update([
                'broadcast_requested' => true,
                'broadcast_pid' => null,
                'broadcast_started_at' => null,
                'broadcast_error' => null,
                'broadcast_fail_count' => 0,
                'broadcast_last_exit_code' => null,
                'broadcast_restart_locked' => false,
                'broadcast_transcode_session_id' => null,
                'broadcast_boot_recovery_until' => $gracePeriodUntil,
                'broadcast_last_connection_at' => null,
                // Reset sequences — stale segments were just deleted, so we start fresh
                'broadcast_segment_sequence' => 0,
                'broadcast_discontinuity_sequence' => 0,
            ]);

            $recovered++;

            Log::info('BOOT RECOVERY: Cleaned up and marked network for broadcast restart', [
                'network_id' => $net->id,
                'network_name' => $net->name,
                'grace_period_until' => $gracePeriodUntil->toIso8601String(),
            ]);
        }

        if ($recovered > 0) {
            Log::info("BOOT RECOVERY: Recovered {$recovered} network(s) for broadcast");
            Log::info('🚀 CONTAINER BOOT RECOVERY COMPLETE: Broadcasting systems are ready');

            // Direct console output to ensure it shows up in container logs
            if (! app()->runningUnitTests()) {
                echo "🚀 [BOOT RECOVERY] Container recovery complete - {$recovered} network(s) ready for broadcasting\n";
            }
        }

        return $recovered;
    }

    /**
     * Wait for the m3u-proxy service to become reachable.
     *
     * During container boot, supervisor starts both Laravel and the proxy
     * concurrently. The proxy may not be ready when boot recovery runs,
     * so we poll its health endpoint with a short backoff.
     *
     * @param  int  $maxAttempts  Maximum number of attempts
     * @param  int  $intervalSeconds  Seconds between attempts
     * @return bool True if the proxy responded, false if all attempts failed
     */
    protected function waitForProxy(int $maxAttempts = 6, int $intervalSeconds = 5): bool
    {
        for ($attempt = 1; $attempt <= $maxAttempts; $attempt++) {
            try {
                $response = $this->getProxyService()->proxyRequest('GET', '/health');
                if ($response->successful()) {
                    Log::info('BOOT RECOVERY: Proxy is ready', ['attempt' => $attempt]);

                    return true;
                }
            } catch (\Exception $e) {
                // Proxy not ready yet
            }

            if ($attempt < $maxAttempts) {
                Log::info("BOOT RECOVERY: Waiting for proxy to start (attempt {$attempt}/{$maxAttempts})...");
                sleep($intervalSeconds);
            }
        }

        Log::warning('BOOT RECOVERY: Proxy did not become ready within timeout — cleanup calls may fail');

        return false;
    }

    /**
     * Compute the next programme's stream configuration for proxy auto-transition.
     *
     * Returns a payload array suitable for the `next_stream_config` key in the
     * broadcast start request. The proxy uses it to immediately start the next
     * FFmpeg process when the current one exits with code 0, eliminating the
     * Laravel callback round-trip and reducing the inter-programme gap.
     *
     * Returns null when no next programme exists or its stream URL cannot be resolved.
     */
    protected function computeNextStreamConfig(Network $network, NetworkProgramme $currentProgramme): ?array
    {
        $nextProgramme = $network->getNextProgramme();

        if (! $nextProgramme) {
            return null;
        }

        $nextStreamUrl = $this->getStreamUrl($network, $nextProgramme, 0);

        if (! $nextStreamUrl) {
            Log::debug('computeNextStreamConfig: could not resolve next stream URL', [
                'network_id' => $network->id,
                'next_programme_id' => $nextProgramme->id,
            ]);

            return null;
        }

        $nextDuration = (int) $nextProgramme->start_time->diffInSeconds($nextProgramme->end_time);
        $callbackUrl = $this->getProxyService()->getBroadcastCallbackUrl();
        $nextSubtitleInfo = $this->resolveSubtitleInfo($network, $nextProgramme, 0);

        $config = [
            'stream_url' => $nextStreamUrl,
            'seek_seconds' => 0,
            'duration_seconds' => $nextDuration,
            'segment_duration' => $network->segment_duration ?? 6,
            'hls_list_size' => $network->hls_list_size ?? 20,
            'transcode' => ($network->transcode_mode ?? null) === TranscodeMode::Local,
            'video_bitrate' => $network->video_bitrate ? (string) $network->video_bitrate : null,
            'audio_bitrate' => $network->audio_bitrate ?? 192,
            'video_resolution' => $network->video_resolution,
            'video_codec' => $network->video_codec,
            'audio_codec' => $network->audio_codec,
            'preset' => $network->transcode_preset,
            'hwaccel' => $network->hwaccel,
            // Preferred audio language forwarded to the proxy for FFmpeg -map selection.
            // Null in Server mode (the stream URL already carries AudioStreamIndex).
            'preferred_audio_language' => ($network->transcode_mode ?? null) !== TranscodeMode::Server
                ? $this->resolveTrackPreference($network, $nextProgramme->contentable, 'preferred_audio_track')
                : null,
            'subtitles_enabled' => $this->subtitlesEnabledForProxy($network, $nextProgramme->contentable),
            'subtitle_url' => $nextSubtitleInfo['url'],
            'subtitle_language' => $nextSubtitleInfo['language'],
            // A next programme always starts from its own beginning, so neither the video
            // nor the subtitle needs seeking — kept explicit so the proxy's auto-transition
            // payload is symmetric with the initial start payload.
            'subtitle_seek_seconds' => 0,
            'callback_url' => $callbackUrl,
        ];

        // Attach provider-specific headers (same logic as startViaProxy).
        try {
            $integration = $network->mediaServerIntegration;

            if ($integration && $integration->isPlex()) {
                $parsed = parse_url($nextStreamUrl);
                parse_str($parsed['query'] ?? '', $qs);
                $isServerTranscode = ($network->transcode_mode ?? null) === TranscodeMode::Server;

                if ($isServerTranscode) {
                    $headers = [
                        'X-Plex-Product' => 'Plex Web',
                        'X-Plex-Client-Identifier' => 'm3u-proxy',
                        'X-Plex-Platform' => 'Chrome',
                        'X-Plex-Device' => 'OSX',
                    ];

                    if (! empty($qs['X-Plex-Token'])) {
                        $headers['X-Plex-Token'] = $qs['X-Plex-Token'];
                    }

                    if (! empty($qs['session'])) {
                        $headers['X-Plex-Session-Identifier'] = $qs['session'];
                        $headers['X-Plex-Playback-Session-Id'] = $qs['session'];
                    }

                    if (str_contains($nextStreamUrl, 'start.mpd')) {
                        $headers['Accept'] = 'application/dash+xml';
                    } else {
                        $headers['Accept'] = 'application/vnd.apple.mpegurl';
                    }

                    $config['headers'] = $headers;
                } else {
                    $headers = [];

                    if (! empty($qs['X-Plex-Token'])) {
                        $headers['X-Plex-Token'] = $qs['X-Plex-Token'];
                    }

                    if (! empty($headers)) {
                        $config['headers'] = $headers;
                    }
                }
            }
        } catch (\Exception $e) {
            Log::warning('computeNextStreamConfig: failed to attach provider headers', [
                'network_id' => $network->id,
                'exception_class' => $e::class,
                'exception_code' => $e->getCode(),
            ]);
        }

        return $config;
    }

    /**
     * Resolve the effective track preference (audio or subtitle language/index) for a
     * specific content item: a per-item override on its NetworkContent row takes
     * precedence over the Network-level default. $column is 'preferred_audio_track' or
     * 'preferred_subtitle_track' — both the Network and NetworkContent tables share the
     * same column names.
     *
     * The Network-level default is always a plain ISO 639 code (e.g. "eng") — it's
     * forwarded as-is regardless of mode; both Server (the media server's own fuzzy
     * language matching) and Direct/Local (FFmpeg's `-map ...:m:language:XX` metadata
     * specifier) already understand plain language codes natively.
     *
     * A per-item override from the Track Preferences picker is a composite
     * "{type_relative_position}:{native_id}" string (see
     * NetworkContentRelationManager::getTrackPreferencesAction() /
     * MediaServer::getAvailableTracks()) — neither half works for both modes alone:
     * native_id is the media server's own stream identifier (Plex's database-wide
     * stream ID, Emby's absolute container index), meaningful only to that media
     * server's own PreferredAudioTrack/PreferredSubtitleTrack resolution (Server
     * mode); type_relative_position (e.g. "the 2nd audio stream") is what FFmpeg's
     * plain index specifier (`-map 0:a:{N}?`) needs to select that exact stream when
     * opening the file directly (Direct/Local mode) — unlike the metadata specifier,
     * a plain index degrades gracefully via `?` if the position no longer exists.
     *
     * $content may be null (e.g. a programme with no resolvable contentable) — falls
     * back to the network-level default in that case, same as if no override existed.
     */
    protected function resolveTrackPreference(Network $network, mixed $content, string $column): ?string
    {
        $value = null;

        if ($content instanceof Model) {
            $override = NetworkContent::findForNetwork($network, $content)?->{$column};

            // NOTE: not empty($override) — a resolved position can legitimately be
            // "0" (the first stream of that type), which PHP's empty() treats as
            // falsy. Explicit null/'' checks throughout this method avoid silently
            // dropping that valid pick.
            if ($override !== null && $override !== '') {
                $value = $override;
            }
        }

        $value ??= $network->{$column};

        if ($value === null || $value === '' || ! str_contains($value, ':')) {
            return $value;
        }

        [$position, $nativeId] = explode(':', $value, 2);

        return ($network->transcode_mode ?? null) === TranscodeMode::Server
            ? $nativeId
            : $position;
    }

    /**
     * Whether the proxy should attempt to detect and expose embedded subtitle
     * tracks for this broadcast. Derived from the effective preferred_subtitle_track
     * (per-item override, or the Network-level default — any non-empty value means
     * the operator wants subtitles). Forced off in Server transcode mode, since the
     * media server's own transcode strips subtitle streams before the proxy ever
     * receives the file — the operator's preference would otherwise silently do nothing.
     *
     * $content is optional so existing call sites without a resolved contentable still
     * work (falls back to the network-level default only).
     */
    protected function subtitlesEnabledForProxy(Network $network, mixed $content = null): bool
    {
        $preference = $this->resolveTrackPreference($network, $content, 'preferred_subtitle_track');

        // NOTE: not empty($preference) — a resolved subtitle track position can
        // legitimately be "0" (the first subtitle stream), and PHP's empty("0") is
        // true. That silently disabled subtitles whenever the operator's per-item
        // pick happened to be the first subtitle track in the file.
        return $preference !== null && $preference !== ''
            && ($network->transcode_mode ?? null) !== TranscodeMode::Server;
    }

    /**
     * Whether subtitles should be exposed for the network's CURRENTLY airing
     * programme. Public (unlike subtitlesEnabledForProxy()) because
     * NetworkHlsController needs it to decide whether to synthesize an HLS master
     * playlist referencing a subtitle rendition, or serve the plain video playlist.
     */
    public function subtitlesEnabledForCurrentBroadcast(Network $network): bool
    {
        $content = $network->getCurrentProgramme()?->contentable;

        return $this->subtitlesEnabledForProxy($network, $content);
    }

    /**
     * Resolve a subtitle URL for the current programme from the media server's own
     * metadata (covers embedded AND external/sidecar-file subtitles). Returns null
     * values when subtitles are disabled, unsupported for this content, or the
     * media server integration doesn't implement subtitle lookup (Local/WebDAV/Plex).
     * When this returns a URL, the proxy uses it directly instead of probing the raw
     * video stream — the media server's metadata already knows definitively whether
     * a subtitle exists, which is more complete and cheaper than a fresh ffprobe.
     *
     * Accepts an explicit programme so computeNextStreamConfig() can resolve subtitle
     * info for the upcoming programme's content, not whatever is currently airing —
     * defaults to the current programme for the startViaProxy() call site.
     *
     * $seekSeconds is forwarded to the media server so the subtitle URL can be seeked
     * server-side (rebasing cues to zero at the seek point) to match the video's own
     * server-side seek — keeping both on one timeline origin. The returned 'server_seeked'
     * flag propagates to subtitle_seek_seconds so the proxy never double-seeks the input.
     *
     * When no sidecar/embedded URL can be resolved via the media server's metadata API
     * (Local/WebDAV stubs, or no match found), 'language' still carries the effective
     * preferred language so the proxy can attempt its own embedded-stream language match
     * (-map 0:s:m:language:XX?) instead of falling back to "any subtitle track".
     *
     * @return array{url: ?string, language: ?string, server_seeked: bool}
     */
    protected function resolveSubtitleInfo(Network $network, ?NetworkProgramme $programme = null, int $seekSeconds = 0): array
    {
        $empty = ['url' => null, 'language' => null, 'server_seeked' => false];

        $programme ??= $network->getCurrentProgramme();
        if (! $programme) {
            return $empty;
        }

        $content = $programme->contentable;
        if (! $content) {
            return $empty;
        }

        if (! $this->subtitlesEnabledForProxy($network, $content)) {
            return $empty;
        }

        $preferredLanguage = $this->resolveTrackPreference($network, $content, 'preferred_subtitle_track');
        $noSidecar = ['url' => null, 'language' => $preferredLanguage, 'server_seeked' => false];

        $integration = $network->mediaServerIntegration ?? $this->getIntegrationFromContent($content);
        if (! $integration) {
            return $noSidecar;
        }

        $itemId = $this->getMediaServerItemId($content);
        if (! $itemId) {
            return $noSidecar;
        }

        $subtitle = MediaServerService::make($integration)->getSubtitleUrl($itemId, $seekSeconds, $preferredLanguage);

        return $subtitle ?? $noSidecar;
    }
}
