<?php

namespace App\Jobs;

use App\Models\Playlist;
use App\Models\User;
use App\Services\RustWorker;
use Filament\Notifications\Notification;
use Illuminate\Contracts\Queue\ShouldQueue;
use Illuminate\Foundation\Queue\Queueable;

class RunPlaylistSortAlpha implements ShouldQueue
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
        $rules = collect($this->playlist->sort_alpha_config ?? [])
            ->filter(fn (array $rule): bool => $rule['enabled'] ?? false);

        if ($rules->isEmpty()) {
            return;
        }

        // Queued on its own (outside the sync pipeline): the Rust worker runs the rules and its
        // PlaylistRulesRun sends the summary and resumes this job's chain
        $rustWorker = app(RustWorker::class);
        $rustWorker->runFindReplaceRules($this->playlist, ['sync_run_id' => null, 'chain' => $rustWorker->takeChain($this)], false, true);
    }

    /**
     * Tell the user which sort rules ran (nothing when none did).
     *
     * @param  array{live: int, vod: int, series: int}  $counts
     */
    public static function notifyCompleted(Playlist $playlist, array $counts, float $completedIn): void
    {
        $liveRulesRun = $counts['live'];
        $vodRulesRun = $counts['vod'];
        $seriesRulesRun = $counts['series'];
        if (($liveRulesRun + $vodRulesRun + $seriesRulesRun) === 0) {
            return;
        }

        $user = User::find($playlist->user_id);

        $parts = [];
        if ($liveRulesRun > 0) {
            $parts[] = "{$liveRulesRun} live ".($liveRulesRun === 1 ? 'rule' : 'rules');
        }
        if ($vodRulesRun > 0) {
            $parts[] = "{$vodRulesRun} VOD ".($vodRulesRun === 1 ? 'rule' : 'rules');
        }
        if ($seriesRulesRun > 0) {
            $parts[] = "{$seriesRulesRun} Series ".($seriesRulesRun === 1 ? 'rule' : 'rules');
        }
        $summary = implode(' and ', $parts);

        Notification::make()
            ->success()
            ->title('Sort Alpha completed')
            ->body("Ran {$summary} for \"{$playlist->name}\" in {$completedIn}s.")
            ->broadcast($user)
            ->sendToDatabase($user);
    }
}
