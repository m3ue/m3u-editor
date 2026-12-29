<?php

namespace App\Services;

use App\Enums\DvrRecordingStatus;
use App\Enums\DvrRuleType;
use App\Jobs\PostProcessDvrRecording;
use App\Jobs\SendPushNotificationRelay;
use App\Models\CustomPlaylist;
use App\Models\DvrRecording;
use App\Models\MergedPlaylist;
use App\Models\Playlist;
use App\Models\TvNotification;
use App\Notifications\Notification as AppNotification;
use App\Support\PrivateNetworkGuard;
use Exception;
use Filament\Notifications\Notification;
use Illuminate\Support\Facades\Log;

/**
 * DvrRecorderService - Delegates FFmpeg process management to the m3u-proxy.
 *
 * Responsibilities:
 * - Start a DVR broadcast on the proxy (via BroadcastManager)
 * - Stop a running broadcast via the proxy API
 * - Recover stale RECORDING rows on app boot
 *
 * The proxy handles all FFmpeg lifecycle, HLS segment preservation (dvr_mode),
 * hardware acceleration, and post-recording callbacks. No PIDs or sleep loops here.
 */
class DvrRecorderService
{
    public function __construct(protected M3uProxyService $proxy) {}

    /**
     * Recover from a crash by marking any stale RECORDING rows as FAILED.
     * Called once on application boot.
     *
     * Each stale recording is updated individually so DvrRecordingStatusEvent
     * fires for the live TV app. One aggregated TvNotification and one
     * SendPushNotificationRelay are created per effective playlist.
     */
    public function recoverFromCrash(): void
    {
        $stale = DvrRecording::recording()
            ->with('dvrSetting.playlist', 'dvrSetting.customPlaylist', 'dvrSetting.mergedPlaylist')
            ->get();

        if ($stale->isEmpty()) {
            return;
        }

        Log::warning('DVR crash recovery: marking stale RECORDING entries as FAILED', [
            'count' => $stale->count(),
        ]);

        /** @var array<string, array{playlist: Playlist|CustomPlaylist|MergedPlaylist, count: int}> $byPlaylist */
        $byPlaylist = [];

        foreach ($stale as $recording) {
            $recording->update([
                'status' => DvrRecordingStatus::Failed->value,
                'error_message' => 'Server restarted during recording',
                'proxy_network_id' => null,
            ]);

            $playlist = $recording->dvrSetting?->owner();
            if ($playlist) {
                $playlistKey = $playlist->getMorphClass().':'.$playlist->id;
                $byPlaylist[$playlistKey] ??= ['playlist' => $playlist, 'count' => 0];
                $byPlaylist[$playlistKey]['count']++;
            }
        }

        foreach ($byPlaylist as $entry) {
            /** @var Playlist|CustomPlaylist|MergedPlaylist $playlist */
            $playlist = $entry['playlist'];
            $count = $entry['count'];
            $label = $count === 1
                ? __('Recording Failed')
                : __(':count recordings failed', ['count' => $count]);

            AppNotification::make()
                ->title($label)
                ->body(__('Server restarted during recording'))
                ->status('danger')
                ->tvBroadcast($playlist, 'dvr');
        }
    }

    /**
     * Start recording by launching a DVR broadcast on the proxy.
     *
     * The proxy manages the FFmpeg process, preserves all HLS segments (dvr_mode=true),
     * and calls back the editor when the recording ends or fails.
     */
    public function start(DvrRecording $recording): void
    {
        if ($recording->status !== DvrRecordingStatus::Scheduled) {
            Log::warning('DVR start skipped - recording not in SCHEDULED state', [
                'recording_id' => $recording->id,
                'status' => $recording->status->value,
            ]);

            return;
        }

        $setting = $recording->dvrSetting;
        if (! $setting) {
            throw new Exception("DvrSetting not found for recording {$recording->id}");
        }

        [$streamUrl, $origins] = $this->resolveCaptureUrl($recording);

        Log::info('DVR: Starting proxy broadcast', [
            'recording_id' => $recording->id,
            'title' => $recording->title,
            'stream_url' => $streamUrl,
        ]);

        $networkId = $this->proxy->startDvrBroadcast($recording, $setting, $streamUrl, $origins);

        $recording->update([
            'status' => DvrRecordingStatus::Recording->value,
            'actual_start' => now(),
            'proxy_network_id' => $networkId,
            'attempt_count' => ($recording->attempt_count ?? 0) + 1,
        ]);

        Log::info('DVR: Proxy broadcast started', [
            'recording_id' => $recording->id,
            'proxy_network_id' => $networkId,
            'title' => $recording->title,
        ]);

        if ($user = $recording->user) {
            Notification::make()
                ->success()
                ->title('Recording Started')
                ->body($recording->title)
                ->broadcast($user)
                ->sendToDatabase($user);
        }

        $recording->notifyTv(__('Recording Started'), 'info');
    }

    /**
     * Restart a recording the proxy is no longer running, typically because the
     * proxy restarted mid-recording.
     *
     * The proxy resumes into the recording's existing segment directory (its
     * playlist is appended to, not replaced) and only records what's left of the
     * airing window, so the result is still a single file with a short gap.
     * This is the same airing attempt, so attempt_count is left alone.
     */
    public function resume(DvrRecording $recording): void
    {
        if ($recording->status !== DvrRecordingStatus::Recording) {
            return;
        }

        $setting = $recording->dvrSetting;
        if (! $setting) {
            throw new Exception("DvrSetting not found for recording {$recording->id}");
        }

        [$streamUrl, $origins] = $this->resolveCaptureUrl($recording);

        Log::warning('DVR: Resuming recording missing from the proxy', [
            'recording_id' => $recording->id,
            'proxy_network_id' => $recording->proxy_network_id,
            'title' => $recording->title,
        ]);

        $networkId = $this->proxy->startDvrBroadcast($recording, $setting, $streamUrl, $origins);

        if ($networkId !== $recording->proxy_network_id) {
            $recording->update(['proxy_network_id' => $networkId]);
        }
    }

    /**
     * Resolve the URL the proxy should capture a recording from, persisting it to
     * stream_url when it changed.
     *
     * @return array{string, array<int, string>|null} The URL, and the private origins the capture may reach (PrivateNetworkGuard::streamOrigins()).
     */
    private function resolveCaptureUrl(DvrRecording $recording): array
    {
        // If there's already an active stream on the proxy for this channel, piggyback
        // off it by using the stream's local proxy URL as the broadcast source. This
        // avoids creating a second upstream connection to the provider, which can cause
        // circuit-breaker drops (provider kills one connection when a second opens).
        // Checked before selecting a provider profile, so sharing a stream never reserves a slot.
        $channel = $recording->channel;
        // The proxy's own URLs, which it made for a stream already held to its owner's reach
        $fromProxy = false;
        $activeStreamUrl = $channel ? $this->proxy->getActiveStreamUrlForChannel($channel->id) : null;

        if ($activeStreamUrl) {
            Log::info('DVR: Piggybacking off existing stream', [
                'recording_id' => $recording->id,
                'proxy_url' => $activeStreamUrl,
            ]);
            $streamUrl = $activeStreamUrl;
            $fromProxy = true;
        } elseif ($channel) {
            $rawUrl = $channel->url_custom ?? $channel->url ?? $recording->stream_url;

            // When the channel's source playlist pools provider profiles, resolve the
            // URL through the proxy so a provider profile is selected and its capacity
            // reserved - a DVR recording should draw from the pool exactly as a live
            // viewer does. Fall back to the raw channel URL if resolution fails so a
            // recording is never lost to a transient proxy/provider error.
            $sourcePlaylist = $channel->playlist;
            if ($sourcePlaylist instanceof Playlist && $sourcePlaylist->profiles_enabled) {
                try {
                    $streamUrl = $this->proxy->getChannelUrl(
                        $sourcePlaylist,
                        $channel,
                        null,
                        null,
                        $recording->user?->name,
                        // A resumed recording is already marked as recording, so it would be
                        // handed its own playlist as its source.
                        reuseDvrRecording: $recording->status !== DvrRecordingStatus::Recording,
                    );
                    $fromProxy = ! empty($streamUrl);
                    if (! $fromProxy) {
                        $streamUrl = $rawUrl;
                    }
                } catch (\Throwable $e) {
                    // UNRESOLVED - behavior still being decided.
                    //
                    // getChannelUrl() aborts (503) when every provider profile is at
                    // capacity. Right now we swallow that and fall back to the raw
                    // primary-account URL so the recording is never lost, relying on the
                    // fact that most providers boot an older stream when a new one starts,
                    // so DVR effectively wins.
                    //
                    // The counter-argument: the whole point of pooled profiles is to
                    // manage the connection budget explicitly and reject at the limit.
                    // Silently exceeding it here undermines that. The alternative is to
                    // rethrow (or only catch genuinely transient errors) and let a
                    // capacity-blocked recording fail loudly.
                    //
                    // TODO: decide between "DVR always wins (current)" vs "respect the
                    // pool limit and fail the recording". Revisit once real-world pooled
                    // DVR usage tells us which matters more.
                    Log::warning('DVR: pooled-provider URL resolution failed, using raw channel URL', [
                        'recording_id' => $recording->id,
                        'exception' => $e->getMessage(),
                    ]);
                    $streamUrl = $rawUrl;
                }
            } else {
                $streamUrl = $rawUrl;
            }
        } else {
            $streamUrl = $recording->stream_url;
        }

        if (empty($streamUrl)) {
            throw new Exception("Recording {$recording->id} has no stream_url - cannot start");
        }

        $origins = PrivateNetworkGuard::streamOrigins($recording->user_id);
        // The proxy's own streams are its to serve, also one saved by an earlier start
        if ($origins !== null && ($fromProxy || PrivateNetworkGuard::sameOrigin($this->proxy->getInternalBaseUrl(), $streamUrl))) {
            $origins[] = $streamUrl;
        }
        if (! PrivateNetworkGuard::streamSourceAllowed($streamUrl, $origins)) {
            throw new Exception(PrivateNetworkGuard::privateAddressRefusal());
        }

        if ($streamUrl !== $recording->stream_url) {
            $recording->stream_url = $streamUrl;
            $recording->saveQuietly();
        }

        return [$streamUrl, $origins];
    }

    /**
     * Stop recording by signalling the proxy to terminate the broadcast.
     *
     * The proxy retains segment files after /stop, so post-processing can fetch
     * them via HTTP afterward. We do NOT clear proxy_network_id here - the
     * downloader needs it. It is cleared after successful cleanup in post-processing.
     */
    public function stop(DvrRecording $recording): void
    {
        $networkId = $recording->proxy_network_id;

        if (! $networkId) {
            Log::warning('DVR stop: no proxy_network_id on recording - assuming already stopped', [
                'recording_id' => $recording->id,
            ]);
            $this->finalizeStop($recording);

            return;
        }

        Log::info('DVR: Stopping proxy broadcast', [
            'recording_id' => $recording->id,
            'proxy_network_id' => $networkId,
        ]);

        $this->proxy->stopDvrBroadcast($networkId);

        $this->finalizeStop($recording);
    }

    /**
     * Cancel a recording - stops the proxy broadcast (if any) and marks as cancelled.
     *
     * NOTE: We do NOT cleanup the proxy files here. The callback will fire when
     * FFmpeg actually stops, and post-processing will handle cleanup. This ensures
     * we don't delete segments that are still being written.
     *
     * A recording that had already started (proxy_network_id was set) has real
     * footage worth keeping — the user may choose to keep this recording rather
     * than discard it (see XtreamApiController::cancelDvrRecording / the TV app's
     * "Keep recording" option), so it goes through the same stop → post-processing
     * pipeline as a natural completion instead of being marked Cancelled directly.
     * It ends up Completed (playable) like any other recording; user_cancelled and
     * error_message are preserved through post-processing as a "stopped early" marker.
     * A recording that never started (still Scheduled) has nothing to process, so
     * it's marked Cancelled immediately as before.
     */
    public function cancel(DvrRecording $recording): void
    {
        $networkId = $recording->proxy_network_id;
        $hadFootage = (bool) $networkId;

        if ($networkId) {
            $this->proxy->stopDvrBroadcast($networkId);
            // Do NOT cleanup here - let the callback and post-processing handle it
            // so we don't delete segments that are still being written
        }

        // Delete "once" rules on cancel regardless of outcome below - they're one-shot.
        $rule = $recording->recordingRule;
        if ($rule && $rule->type === DvrRuleType::Once) {
            $rule->delete();

            Log::info('DVR cancel: deleted once-rule', [
                'recording_id' => $recording->id,
                'rule_id' => $rule->id,
            ]);
        }

        if (! $hadFootage) {
            $recording->update([
                'status' => DvrRecordingStatus::Cancelled->value,
                'actual_end' => now(),
                'proxy_network_id' => null,
                'error_message' => 'Cancelled by user',
                'user_cancelled' => true,
            ]);

            $recording->notifyTv(__('Recording Cancelled'), 'warning');

            return;
        }

        $recording->update([
            'actual_end' => now(),
            'error_message' => 'Cancelled by user',
            'user_cancelled' => true,
        ]);

        $recording->notifyTv(__('Recording Cancelled'), 'warning');

        $this->finalizeStop($recording);
    }

    /**
     * Release a recording's proxy-side broadcast/segment files without running
     * post-processing.
     *
     * PostProcessDvrRecording normally owns this cleanup (see
     * DvrPostProcessorService), but that job may never get the chance to run
     * on a recording that's about to be deleted - e.g. the TV app's "Delete
     * recording" choice calls cancel_dvr_recording then delete_dvr_recording
     * back-to-back, well before the (delayed/callback-triggered) job executes.
     * Call this before deleting a recording that still has a proxy_network_id
     * so those resources aren't leaked. Safe to call on a recording the job
     * already cleaned up - proxy_network_id will already be null by then.
     */
    public function releaseProxyResources(DvrRecording $recording): void
    {
        if ($recording->proxy_network_id) {
            $this->proxy->cleanupDvrBroadcast($recording->proxy_network_id);
        }
    }

    /**
     * Transition a stopped recording to POST_PROCESSING and dispatch the concat job.
     *
     * proxy_network_id is intentionally preserved through post-processing so the
     * HLS downloader can fetch segments from the proxy. It will be cleared after
     * successful cleanup at the end of post-processing.
     *
     * The proxy sends a callback (programme_ended/recording_stopped) when FFmpeg
     * actually stops - that callback is the authoritative signal to dispatch
     * post-processing. This method's dispatch is a safety net: it only fires
     * after a long delay (60s) in case the callback is never received.
     */
    private function finalizeStop(DvrRecording $recording): void
    {
        if (in_array($recording->status, [
            DvrRecordingStatus::Cancelled,
            DvrRecordingStatus::Failed,
        ])) {
            return;
        }

        $recording->update([
            'status' => DvrRecordingStatus::PostProcessing->value,
        ]);

        // Safety net: if the proxy callback never arrives, fall back to post-processing
        // after 60s. By that point FFmpeg is definitely done flushing segments.
        // The callback (if it arrives) will dispatch immediately and this will be a no-op.
        PostProcessDvrRecording::dispatch($recording->id)
            ->onQueue('dvr-post')
            ->delay(now()->addSeconds(60));

        Log::info('DVR: Post-processing queued (fallback)', [
            'recording_id' => $recording->id,
            'proxy_network_id' => $recording->proxy_network_id,
        ]);
    }
}
