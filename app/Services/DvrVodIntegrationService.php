<?php

namespace App\Services;

use App\Models\Channel;
use App\Models\DvrRecording;
use App\Models\Episode;
use App\Models\Playlist;
use Illuminate\Support\Facades\URL;

/**
 * DvrVodIntegrationService - the signed stream URLs of DVR recordings in the VOD library.
 *
 * Filing a completed recording in the library (EnrichDvrMetadata, IntegrateDvrRecordingToVod)
 * runs in the Rust app (`rust-worker/src/dvr/library.rs`, which builds the same URLs); this
 * keeps the re-signing the Playlist model does when its default login changes.
 */
class DvrVodIntegrationService
{
    /**
     * Rewrite a playlist's DVR VOD stream URLs in the current signed form. Entries
     * integrated before signed URLs stored the owner's name and playlist UUID, which
     * stop working (and would leak the owner login) once UUID login is off.
     */
    public function refreshStreamUrls(Playlist $playlist): void
    {
        foreach ([Channel::class, Episode::class] as $model) {
            $model::query()
                ->where('playlist_id', $playlist->id)
                ->whereNotNull('dvr_recording_id')
                ->with('dvrRecording.dvrSetting')
                ->lazyById()
                ->each(function (Channel|Episode $item): void {
                    if ($item->dvrRecording) {
                        $item->updateQuietly(['url' => $this->buildStreamUrl($item->dvrRecording)]);
                    }
                });
        }
    }

    /**
     * Build the stream URL for a DVR recording:
     *   /dvr/signed/{recording-uuid}.{ext}?signature=...
     *
     * The URL is stored on the VOD entry and reaches whoever plays it (guests
     * included, e.g. raw M3U output or the Xtream redirect when the proxy is off),
     * so it is signed for this one recording rather than carrying the owner's
     * credentials. It works in any media player without additional login.
     */
    private function buildStreamUrl(DvrRecording $recording): string
    {
        $signedPath = URL::signedRoute('dvr.recording.stream.signed', [
            'uuid' => $recording->uuid,
            'format' => $recording->dvrSetting?->dvr_output_format ?? 'ts',
        ], absolute: false);

        // DVR_STREAM_BASE_URL lets operators override APP_URL so that
        // proxies running in separate containers can reach the editor
        // using the internal Docker hostname rather than localhost.
        $streamBase = config('dvr.stream_base_url');
        if ($streamBase) {
            return rtrim($streamBase, '/').$signedPath;
        }

        return url($signedPath);
    }
}
