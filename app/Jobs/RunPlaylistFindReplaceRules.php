<?php

namespace App\Jobs;

use App\Models\Playlist;
use App\Models\User;
use App\Services\RustWorker;
use Filament\Notifications\Notification;
use Illuminate\Contracts\Queue\ShouldQueue;
use Illuminate\Foundation\Queue\Queueable;

class RunPlaylistFindReplaceRules implements ShouldQueue
{
    use Queueable;

    /**
     * The number of seconds the job can run before timing out.
     */
    public int $timeout = 900;

    /**
     * Create a new job instance.
     */
    public function __construct(
        public Playlist $playlist,
    ) {
        //
    }

    /**
     * Execute the job.
     */
    public function handle(): void
    {
        $rules = collect($this->playlist->find_replace_rules ?? [])
            ->filter(fn (array $rule): bool => $rule['enabled'] ?? false);

        if ($rules->isEmpty()) {
            return;
        }

        // Queued on its own (outside the sync pipeline): the Rust worker runs the rules and its
        // App\Jobs\RustWorker\PlaylistRulesRun sends the summary and resumes this job's chain
        $rustWorker = app(RustWorker::class);
        $rustWorker->runFindReplaceRules($this->playlist, ['sync_run_id' => null, 'chain' => $rustWorker->takeChain($this)], true, false);
    }

    /**
     * Tell the user which saved rules ran.
     *
     * @param  array{live_channels: int, vod_channels: int, series: int, live_groups: int, vod_groups: int, categories: int}  $counts
     */
    public static function notifyCompleted(Playlist $playlist, array $counts, float $completedIn): void
    {
        $liveChannelRulesRun = $counts['live_channels'];
        $vodChannelRulesRun = $counts['vod_channels'];
        $seriesRulesRun = $counts['series'];
        $liveGroupRulesRun = $counts['live_groups'];
        $vodGroupRulesRun = $counts['vod_groups'];
        $categoryRulesRun = $counts['categories'];
        $user = User::find($playlist->user_id);

        $parts = [];
        if ($liveChannelRulesRun > 0) {
            $parts[] = "{$liveChannelRulesRun} live channel ".($liveChannelRulesRun === 1 ? 'rule' : 'rules');
        }
        if ($vodChannelRulesRun > 0) {
            $parts[] = "{$vodChannelRulesRun} VOD channel ".($vodChannelRulesRun === 1 ? 'rule' : 'rules');
        }
        if ($seriesRulesRun > 0) {
            $parts[] = "{$seriesRulesRun} series ".($seriesRulesRun === 1 ? 'rule' : 'rules');
        }
        if ($liveGroupRulesRun > 0) {
            $parts[] = "{$liveGroupRulesRun} live group ".($liveGroupRulesRun === 1 ? 'rule' : 'rules');
        }
        if ($vodGroupRulesRun > 0) {
            $parts[] = "{$vodGroupRulesRun} VOD group ".($vodGroupRulesRun === 1 ? 'rule' : 'rules');
        }
        if ($categoryRulesRun > 0) {
            $parts[] = "{$categoryRulesRun} category ".($categoryRulesRun === 1 ? 'rule' : 'rules');
        }
        $summary = implode(' and ', $parts);

        Notification::make()
            ->success()
            ->title('Saved Find & Replace rules completed')
            ->body("Ran {$summary} for \"{$playlist->name}\" in {$completedIn}s.")
            ->broadcast($user)
            ->sendToDatabase($user);
    }
}
