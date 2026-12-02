<?php

namespace App\Jobs\RustWorker;

use App\Enums\SyncRunPhase;
use App\Jobs\CompleteSyncPhase;
use App\Jobs\RunPlaylistChannelEnableDisableRules;
use App\Jobs\RunPlaylistFindReplaceRules;
use App\Jobs\RunPlaylistSortAlpha;
use App\Jobs\SyncPlexDvrJob;
use App\Models\Playlist;
use App\Models\SyncRun;
use App\Services\SyncPipelineService;
use Illuminate\Contracts\Queue\Job;

/**
 * Pushed onto the `import` queue by the Rust worker once it ran a playlist's saved find &
 * replace rules (`playlist.find-replace-rules`) or channel enable/disable rules
 * (`playlist.channel-enable-rules`) for a sync pipeline phase. Sends the PHP job's
 * notification and continues the phase.
 */
class PlaylistRulesRun
{
    /**
     * @param  array{playlist_id: int, kind: string, result: array<string, mixed>, context: array{sync_run_id: int, sort_alpha?: bool}}  $data
     */
    public function handle(Job $job, array $data): void
    {
        $playlist = Playlist::find($data['playlist_id']);
        $result = $data['result'];
        $runId = $data['context']['sync_run_id'];
        $pipeline = app(SyncPipelineService::class);

        if ($data['kind'] === 'find_replace') {
            if ($playlist !== null) {
                RunPlaylistFindReplaceRules::notifyCompleted($playlist, $result, (float) $result['completed_in']);
            }

            $jobs = [];
            if (($data['context']['sort_alpha'] ?? false) && $playlist !== null) {
                $jobs[] = new RunPlaylistSortAlpha($playlist);
            }
            $jobs[] = new CompleteSyncPhase($runId, SyncRunPhase::FindReplace);
        } else {
            if ($playlist !== null && $result['ran']) {
                if ($result['enabled'] > 0 || $result['disabled'] > 0) {
                    SyncPlexDvrJob::dispatchIfConfigured(trigger: 'channel_enable_rules');
                }
                RunPlaylistChannelEnableDisableRules::notifyCompleted(
                    $playlist,
                    (int) $result['enabled'],
                    (int) $result['disabled'],
                    (float) $result['completed_in'],
                    $result['invalid_rules'],
                );
            }

            $jobs = [new CompleteSyncPhase($runId, SyncRunPhase::ChannelEnableRules)];
        }

        $pipeline->continuePhase($jobs, SyncRun::find($runId));
        $job->delete();
    }
}
