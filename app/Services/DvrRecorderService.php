<?php

namespace App\Services;

use App\Enums\DvrRecordingStatus;
use App\Enums\DvrRuleType;
use App\Jobs\SendPushNotificationRelay;
use App\Models\CustomPlaylist;
use App\Models\DvrRecording;
use App\Models\MergedPlaylist;
use App\Models\Playlist;
use App\Models\TvNotification;
use App\Notifications\Notification as AppNotification;
use Illuminate\Support\Facades\Log;

/**
 * DvrRecorderService - Delegates FFmpeg process management to the m3u-proxy.
 *
 * Responsibilities (the Rust app starts and resumes broadcasts, `dvr.start`):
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
     * The Rust app's post-processing (`dvr.post_process`) normally owns this cleanup, but that job may never get the chance to run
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
        app(RustWorker::class)->postProcessDvrRecording($recording->id, delaySeconds: 60);

        Log::info('DVR: Post-processing queued (fallback)', [
            'recording_id' => $recording->id,
            'proxy_network_id' => $recording->proxy_network_id,
        ]);
    }
}
