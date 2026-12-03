<?php

namespace App\Jobs\RustWorker;

use App\Enums\SyncRunPhase;
use App\Jobs\AutoSyncGroupsToCustomPlaylist;
use App\Jobs\CompleteSyncPhase;
use App\Jobs\MergeChannels;
use App\Jobs\MergeEpisodes;
use App\Jobs\RunPlaylistChannelEnableDisableRules;
use App\Jobs\RunPlaylistFindReplaceRules;
use App\Jobs\RunPlaylistSortAlpha;
use App\Jobs\SyncPlexDvrJob;
use App\Models\Playlist;
use App\Models\SyncRun;
use App\Models\User;
use App\Services\SyncPipelineService;
use Illuminate\Contracts\Queue\Job;

/**
 * Pushed onto the `import` queue by the Rust worker once it ran a playlist's saved find &
 * replace and sort rules (`playlist.find-replace-rules`), channel enable/disable rules
 * (`playlist.channel-enable-rules`), channel merges (`playlist.channel-merge`), the series
 * merge (`playlist.series-merge`) or one Custom Playlist Sync rule
 * (`playlist.custom-playlist-sync`) for a sync pipeline phase. Sends the
 * PHP jobs' notifications and completes the phase (or hands over the next rule).
 */
class PlaylistRulesRun
{
    /**
     * @param  array{playlist_id: int, kind: string, result: array<string, mixed>, context: array{sync_run_id: int, rule?: array<string, mixed>, pending?: array<int, array<string, mixed>>}}  $data
     */
    public function handle(Job $job, array $data): void
    {
        $playlist = Playlist::find($data['playlist_id']);
        $result = $data['result'];
        $runId = $data['context']['sync_run_id'];
        $pipeline = app(SyncPipelineService::class);

        if ($data['kind'] === 'custom_playlist_sync') {
            AutoSyncGroupsToCustomPlaylist::fromArguments($data['context']['rule'])
                ->completeFromRust(array_map('intval', $result['active_group_ids']));

            $pipeline->syncNextCustomPlaylistRule($runId, array_map(
                fn (array $arguments): AutoSyncGroupsToCustomPlaylist => AutoSyncGroupsToCustomPlaylist::fromArguments($arguments),
                $data['context']['pending'],
            ));
            $job->delete();

            return;
        }

        if ($data['kind'] === 'find_replace') {
            if ($playlist !== null && $result['find_replace'] !== null) {
                RunPlaylistFindReplaceRules::notifyCompleted($playlist, $result['find_replace'], (float) $result['find_replace']['completed_in']);
            }
            if ($playlist !== null && $result['sort_alpha'] !== null) {
                RunPlaylistSortAlpha::notifyCompleted($playlist, $result['sort_alpha'], (float) $result['sort_alpha']['completed_in']);
            }

            $jobs = [new CompleteSyncPhase($runId, SyncRunPhase::FindReplace)];
        } elseif ($data['kind'] === 'channel_merge') {
            $user = $playlist !== null ? User::find($playlist->user_id) : null;
            $enabledChanged = false;
            foreach ($result['merges'] as $merge) {
                if ($user !== null) {
                    MergeChannels::notifyCompleted($user, (int) $merge['processed'], (int) $merge['deactivated']);
                }
                $enabledChanged = $enabledChanged || $merge['enabled_changed'];
            }
            // The Channel observer's sync for the channels the merge enabled or disabled
            if ($enabledChanged) {
                SyncPlexDvrJob::dispatchIfConfigured(trigger: 'channel_observer');
            }

            $jobs = [new CompleteSyncPhase($runId, SyncRunPhase::ChannelMerge)];
        } elseif ($data['kind'] === 'series_merge') {
            $user = $playlist !== null ? User::find($playlist->user_id) : null;
            if ($user !== null) {
                MergeEpisodes::notifyCompleted(
                    $user,
                    (int) $result['linked_series'],
                    (int) $result['processed_episodes'],
                    (int) $result['deactivated_episodes'],
                );
            }

            $jobs = [new CompleteSyncPhase($runId, SyncRunPhase::SeriesMerge)];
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
