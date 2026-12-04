<?php

namespace App\Jobs;

use App\Models\Channel;
use App\Models\Playlist;
use App\Models\User;
use App\Services\RustWorker;
use Filament\Notifications\Notification;
use Illuminate\Bus\Queueable;
use Illuminate\Contracts\Queue\ShouldQueue;
use Illuminate\Foundation\Bus\Dispatchable;
use Illuminate\Queue\InteractsWithQueue;
use Illuminate\Queue\SerializesModels;
use Illuminate\Support\Collection;

class MergeChannels implements ShouldQueue
{
    use Dispatchable, InteractsWithQueue, Queueable, SerializesModels;

    /**
     * Create a new job instance.
     */
    public function __construct(
        public readonly User $user,
        public Collection $playlists,
        public int $playlistId,
        public bool $checkResolution = false,
        public bool $deactivateFailoverChannels = false,
        public bool $forceCompleteRemerge = false,
        public bool $preferCatchupAsPrimary = false,
        public ?int $groupId = null,
        public ?array $weightedConfig = null,
        public ?bool $newChannelsOnly = null,
        public ?array $regexPatterns = null,
        public ?array $fallbackMergeConfig = null,
        public string $contentType = 'live',
        public string $mergeKey = 'stream_id',
        public bool $scrubberAwareMasterSelection = false,
    ) {
        $this->contentType = in_array($this->contentType, ['live', 'vod'], true) ? $this->contentType : 'live';
        $this->mergeKey = in_array($this->mergeKey, ['stream_id', 'tmdb_id'], true) ? $this->mergeKey : 'stream_id';

        if ($this->contentType !== 'vod' && $this->mergeKey === 'tmdb_id') {
            $this->mergeKey = 'stream_id';
        }
    }

    /**
     * Execute the job.
     */
    public function handle(): void
    {
        // The Rust worker merges (a manual merge, or the post-sync chain); its PlaylistRulesRun
        // notifies and resumes this job's chain
        $playlist = Playlist::find($this->playlistId);
        if ($playlist === null) {
            return;
        }

        $rustWorker = app(RustWorker::class);
        $rustWorker->mergeChannels($playlist, [$this], [
            'sync_run_id' => null,
            'user_id' => $this->user->id,
            'chain' => $rustWorker->takeChain($this),
        ]);
    }

    /**
     * This merge's settings for the Rust worker's `playlist.channel-merge` job.
     *
     * @return array<string, mixed>
     */
    public function rustOptions(): array
    {
        return [
            'user_id' => $this->user->id,
            'playlists' => $this->playlists->values()->all(),
            'playlist_id' => $this->playlistId,
            'check_resolution' => $this->checkResolution,
            'deactivate_failover_channels' => $this->deactivateFailoverChannels,
            'force_complete_remerge' => $this->forceCompleteRemerge,
            'prefer_catchup_as_primary' => $this->preferCatchupAsPrimary,
            'group_id' => $this->groupId,
            'weighted_config' => $this->weightedConfig,
            'new_channels_only' => $this->newChannelsOnly,
            'regex_patterns' => $this->regexPatterns,
            'fallback_merge_config' => $this->fallbackMergeConfig,
            'content_type' => $this->contentType,
            'merge_key' => $this->mergeKey,
            'scrubber_aware_master_selection' => $this->scrubberAwareMasterSelection,
        ];
    }

    /**
     * Tell the user how many channels the merge linked.
     */
    public static function notifyCompleted(User $user, int $processed, int $deactivatedCount = 0): void
    {
        if ($processed > 0) {
            $body = "Merged {$processed} channels successfully.";
            if ($deactivatedCount > 0) {
                $body .= " {$deactivatedCount} failover channels were deactivated.";
            }
        } else {
            $body = 'No channels were merged.';
        }

        Notification::make()
            ->title('Channel merge complete')
            ->body($body)
            ->success()
            ->broadcast($user)
            ->sendToDatabase($user);
    }
}
